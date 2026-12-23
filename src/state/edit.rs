use anyhow::{Result, ensure};
use nonempty::NonEmpty;

use super::AppState;
use super::instruments::InstrumentIndex;
use super::name::normalize_and_validate_name;
use super::pattern::{Effect, Note, Octave, Pattern, Semitone, Slot, Track, TrackColumn, Velocity};
use super::sequence::Sequence;
use crate::utils::{Adjustable, NonEmptyExt, TwoDigits, fresh_name};

#[derive(Clone, Copy, Debug)]
pub enum SequenceEdit {
  MoveUp,
  MoveDown,
  Duplicate,
  Remove,
  ExtendLoop,
  ClearLoop,
}

/// Persisted sequence data, excluding the editor's focus.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SequenceDocument {
  pub titles: NonEmpty<String>,
  pub end_of_song: usize,
  pub loop_region: Option<(usize, usize)>,
}

impl From<&Sequence> for SequenceDocument {
  fn from(sequence: &Sequence) -> Self {
    Self {
      titles: sequence.titles.clone(),
      end_of_song: sequence.end_of_song,
      loop_region: sequence.loop_region,
    }
  }
}

/// A slot's location in the pattern list, independent of editor focus.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SlotTarget {
  pub pattern_index: usize,
  pub row_index: usize,
  pub track_index: usize,
}

/// The requested change to a slot.
#[derive(Debug)]
pub enum SlotEdit {
  SetNote(Note),
  RemoveNote,
  Clear,
  Adjust {
    column: TrackColumn,
    increase: bool,
    small_step: bool,
  },
  SetBound {
    column: TrackColumn,
    maximum: bool,
  },
  SetInstrument(InstrumentIndex),
  SetVelocity(Velocity),
  SetEffect(Option<Effect>),
  SetEffectValue(TwoDigits),
}

/// An edit request, resolved against the current document before it is applied.
#[derive(Debug)]
pub enum Command {
  RenameSong { title: String },
  EditSlot { target: SlotTarget, edit: SlotEdit },
  EditSequence { index: usize, edit: SequenceEdit },
  InsertPattern { sequence_index: usize },
  DuplicatePattern { sequence_index: usize },
  DeletePattern { sequence_index: usize },
  RenamePattern { pattern_index: usize, title: String },
  NormalizeVelocities,
}

/// A concrete document change, independent of editor focus and external effects.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
  SongTitleChanged {
    before: String,
    after: String,
  },
  SlotChanged {
    target: SlotTarget,
    pattern_title: String,
    before: Option<Slot>,
    after: Option<Slot>,
  },
  SequenceChanged {
    before: SequenceDocument,
    after: SequenceDocument,
  },
  PatternChanged {
    index: usize,
    before: Option<Pattern>,
    after: Option<Pattern>,
  },
}

/// The changes belonging to one logical edit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Transaction {
  events: NonEmpty<Event>,
}

impl Command {
  /// Validate the request and produce a transaction, or none for a no-op.
  pub fn prepare(self, state: &AppState) -> Result<Option<Transaction>> {
    match self {
      Self::RenameSong { title } => {
        let after = normalize_and_validate_name("Song title", &title)?;
        if after == state.song_title {
          return Ok(None);
        }
        Ok(Some(Transaction {
          events: NonEmpty::new(Event::SongTitleChanged {
            before: state.song_title.clone(),
            after,
          }),
        }))
      }
      Self::EditSlot { target, edit } => {
        let pattern = state
          .patterns
          .get(target.pattern_index)
          .ok_or_else(|| anyhow::anyhow!("Pattern index is out of bounds"))?;
        ensure!(
          target.row_index < pattern.num_rows.get(),
          "Row index is out of bounds"
        );
        ensure!(
          target.track_index < state.track_titles.len(),
          "Track index is out of bounds"
        );
        let before = pattern.get_slot(target.row_index, target.track_index);
        let mut after = before.clone();
        edit.apply(&mut after, state);
        if before == after {
          return Ok(None);
        }
        Ok(Some(Transaction {
          events: NonEmpty::new(Event::SlotChanged {
            target,
            pattern_title: pattern.title.clone(),
            before,
            after,
          }),
        }))
      }
      Self::EditSequence { index, edit } => {
        let sequence = edit_sequence(&state.sequence, index, edit)?;
        Ok(sequence_event(&state.sequence, &sequence).map(single_event))
      }
      Self::RenamePattern {
        pattern_index,
        title,
      } => prepare_pattern_rename(state, pattern_index, &title),
      Self::InsertPattern { sequence_index } | Self::DuplicatePattern { sequence_index } => {
        prepare_pattern_insertion(
          state,
          sequence_index,
          matches!(self, Self::DuplicatePattern { .. }),
        )
      }
      Self::DeletePattern { sequence_index } => prepare_pattern_deletion(state, sequence_index),
      Self::NormalizeVelocities => Ok(prepare_velocity_normalization(state)),
    }
  }
}

fn prepare_velocity_normalization(state: &AppState) -> Option<Transaction> {
  let mut events = Vec::new();
  for (pattern_index, pattern) in state.patterns.iter().enumerate() {
    for (track_index, track) in pattern.tracks.iter().enumerate() {
      for (row_index, slot) in track.notes.iter().enumerate() {
        let Some(Slot::Note(note)) = slot else {
          continue;
        };
        if note.velocity.0 == 0 {
          continue;
        }
        let mut normalized = note.clone();
        normalized.velocity = state
          .instruments
          .snap_velocity(note.instrument, note.velocity);
        // Zero represents note-off, even when a layer midpoint rounds to zero.
        normalized.velocity.0 = normalized.velocity.0.max(1);
        if normalized != *note {
          events.push(Event::SlotChanged {
            target: SlotTarget {
              pattern_index,
              row_index,
              track_index,
            },
            pattern_title: pattern.title.clone(),
            before: slot.clone(),
            after: Some(Slot::Note(normalized)),
          });
        }
      }
    }
  }
  NonEmpty::from_vec(events).map(|events| Transaction { events })
}

fn pattern_title_available(state: &AppState, title: &str, except: Option<usize>) -> bool {
  !state
    .patterns
    .iter()
    .enumerate()
    .any(|(index, pattern)| Some(index) != except && pattern.title == title)
}

fn prepare_pattern_rename(
  state: &AppState,
  pattern_index: usize,
  title: &str,
) -> Result<Option<Transaction>> {
  let pattern = state
    .patterns
    .get(pattern_index)
    .ok_or_else(|| anyhow::anyhow!("Pattern index is out of bounds"))?;
  let title = normalize_and_validate_name("Pattern title", title)?;
  ensure!(
    pattern_title_available(state, &title, Some(pattern_index)),
    "Pattern title already exists"
  );
  if pattern.title == title {
    return Ok(None);
  }
  let mut after = pattern.clone();
  after.title = title.clone();
  let mut sequence = state.sequence.clone();
  for reference in sequence.titles.iter_mut() {
    if *reference == pattern.title {
      reference.clone_from(&title);
    }
  }
  let mut events = vec![Event::PatternChanged {
    index: pattern_index,
    before: Some(pattern.clone()),
    after: Some(after),
  }];
  events.extend(sequence_event(&state.sequence, &sequence));
  Ok(Some(transaction(events)))
}

fn prepare_pattern_insertion(
  state: &AppState,
  sequence_index: usize,
  duplicate: bool,
) -> Result<Option<Transaction>> {
  ensure!(
    sequence_index < state.sequence.titles.len(),
    "Sequence index is out of bounds"
  );
  let pattern = if duplicate {
    let title = &state.sequence.titles[sequence_index];
    let mut pattern = state
      .patterns
      .iter()
      .find(|pattern| pattern.title == *title)
      .ok_or_else(|| anyhow::anyhow!("Pattern not found: {title}"))?
      .clone();
    pattern.title = fresh_name(
      &pattern.title,
      state.patterns.iter().map(|p| p.title.as_str()),
    );
    pattern
  } else {
    let title = (0..)
      .map(|number| match number {
        0 => "New pattern".to_owned(),
        number => format!("New pattern {number}"),
      })
      .find(|title| pattern_title_available(state, title, None))
      .unwrap();
    state.pattern_defaults.make_pattern(title)
  };
  let mut sequence = state.sequence.clone();
  sequence.focus_index = sequence_index;
  sequence.insert_title_at_focus(pattern.title.clone());
  // Inserting after the last song entry must keep the new pattern in the song.
  if sequence_index == state.sequence.end_of_song {
    sequence.end_of_song += 1;
  }
  Ok(Some(pattern_sequence_transaction(
    state,
    &sequence,
    Event::PatternChanged {
      index: state.patterns.len(),
      before: None,
      after: Some(pattern),
    },
  )))
}

fn prepare_pattern_deletion(
  state: &AppState,
  sequence_index: usize,
) -> Result<Option<Transaction>> {
  let title = state
    .sequence
    .titles
    .get(sequence_index)
    .ok_or_else(|| anyhow::anyhow!("Sequence index is out of bounds"))?;
  ensure!(
    state
      .sequence
      .titles
      .iter()
      .take(state.sequence.end_of_song + 1)
      .any(|other| other != title),
    super::DELETE_LAST_SONG_PATTERN_ERROR
  );
  let pattern_index = state
    .patterns
    .iter()
    .position(|pattern| pattern.title == *title)
    .ok_or_else(|| anyhow::anyhow!("Pattern not found: {title}"))?;
  let mut sequence = state.sequence.clone();
  let remaining_song = sequence
    .titles
    .iter()
    .take(sequence.end_of_song + 1)
    .filter(|other| *other != title)
    .count();
  for index in (0..sequence.titles.len()).rev() {
    if sequence.titles[index] == *title {
      sequence
        .titles
        .remove(index)
        .expect("deletion must leave a song title");
    }
  }
  sequence.end_of_song = remaining_song - 1;
  // Removing references may invalidate either endpoint.
  sequence.loop_region = None;
  Ok(Some(pattern_sequence_transaction(
    state,
    &sequence,
    Event::PatternChanged {
      index: pattern_index,
      before: Some(state.patterns[pattern_index].clone()),
      after: None,
    },
  )))
}

fn pattern_sequence_transaction(
  state: &AppState,
  sequence: &Sequence,
  pattern: Event,
) -> Transaction {
  transaction(vec![
    pattern,
    sequence_event(&state.sequence, sequence).expect("pattern edit must change the sequence"),
  ])
}

fn single_event(event: Event) -> Transaction {
  Transaction {
    events: NonEmpty::new(event),
  }
}

fn transaction(events: Vec<Event>) -> Transaction {
  Transaction {
    events: NonEmpty::from_vec(events).expect("transaction must not be empty"),
  }
}

fn sequence_event(before: &Sequence, after: &Sequence) -> Option<Event> {
  let before = SequenceDocument::from(before);
  let after = SequenceDocument::from(after);
  (before != after).then_some(Event::SequenceChanged { before, after })
}

// Save compaction is not recorded, so replayed pattern events must compare
// document contents without treating trailing empty storage as a stale edit.
fn pattern_document_eq(left: &Pattern, right: &Pattern) -> bool {
  fn populated_tracks(pattern: &Pattern) -> &[Track] {
    let len = pattern
      .tracks
      .iter()
      .rposition(|track| track.notes.iter().any(Option::is_some))
      .map_or(0, |index| index + 1);
    &pattern.tracks[..len]
  }

  fn populated_notes(track: &Track) -> &[Option<Slot>] {
    let len = track
      .notes
      .iter()
      .rposition(Option::is_some)
      .map_or(0, |index| index + 1);
    &track.notes[..len]
  }

  let left_tracks = populated_tracks(left);
  let right_tracks = populated_tracks(right);
  left.title == right.title
    && left.num_rows == right.num_rows
    && left.rows_per_beat == right.rows_per_beat
    && left_tracks.len() == right_tracks.len()
    && left_tracks
      .iter()
      .zip(right_tracks)
      .all(|(left, right)| populated_notes(left) == populated_notes(right))
}

pub(super) fn edit_sequence(
  sequence: &Sequence,
  index: usize,
  edit: SequenceEdit,
) -> Result<Sequence> {
  ensure!(
    index < sequence.titles.len(),
    "Sequence index is out of bounds"
  );
  let mut sequence = sequence.clone();
  sequence.focus_index = index;
  let error = match edit {
    SequenceEdit::MoveUp => {
      sequence.move_title_up();
      None
    }
    SequenceEdit::MoveDown => sequence.move_title_down(),
    SequenceEdit::Duplicate => {
      sequence.duplicate_focused_title();
      None
    }
    SequenceEdit::Remove => sequence.soft_remove_focused_title(),
    SequenceEdit::ExtendLoop => {
      sequence.extend_loop_region();
      None
    }
    SequenceEdit::ClearLoop => {
      sequence.clear_loop_region();
      None
    }
  };
  if let Some(error) = error {
    anyhow::bail!(error);
  }
  Ok(sequence)
}

impl SlotEdit {
  fn apply(self, slot: &mut Option<Slot>, state: &AppState) {
    match self {
      Self::SetNote(mut note) => {
        if let Some(effect) = slot.as_ref().and_then(Slot::effect) {
          note.effect = Some(effect);
        }
        *slot = Some(Slot::Note(note));
      }
      Self::RemoveNote => {
        if let Some(Slot::Note(note)) = slot {
          *slot = note.effect.map(Slot::OnlyEffect);
        }
      }
      Self::Clear => *slot = None,
      Self::Adjust {
        column,
        increase,
        small_step,
      } => {
        if let Some(slot) = slot {
          adjust_slot(slot, column, increase, small_step, state);
        }
      }
      Self::SetBound { column, maximum } => {
        if let Some(slot) = slot {
          set_slot_bound(slot, column, maximum, state);
        }
      }
      Self::SetInstrument(instrument) => {
        if let Some(Slot::Note(note)) = slot {
          note.instrument = instrument;
        }
      }
      Self::SetVelocity(velocity) => {
        if let Some(Slot::Note(note)) = slot {
          note.velocity = velocity;
        }
      }
      Self::SetEffect(effect) => match slot {
        Some(Slot::Note(note)) => note.effect = effect,
        _ => *slot = effect.map(Slot::OnlyEffect),
      },
      Self::SetEffectValue(value) => {
        if let Some(effect) = slot.as_mut().and_then(Slot::effect_mut) {
          *effect.value_mut() = value;
        }
      }
    }
  }
}

fn maximum_instrument(state: &AppState) -> InstrumentIndex {
  state.instruments.max_index().unwrap_or(InstrumentIndex(0))
}

fn adjust_slot(
  slot: &mut Slot,
  column: TrackColumn,
  increase: bool,
  small_step: bool,
  state: &AppState,
) {
  match (slot, column) {
    (Slot::Note(note), TrackColumn::Note) => note.adjust((), increase, small_step),
    (Slot::Note(note), TrackColumn::Instrument) => {
      note
        .instrument
        .adjust(maximum_instrument(state), increase, small_step);
    }
    (Slot::Note(note), TrackColumn::Velocity) => {
      state
        .instruments
        .adjust_velocity(note.instrument, &mut note.velocity, increase, small_step)
    }
    (slot, TrackColumn::Effect) => {
      if let Some(effect) = slot.effect_mut() {
        let value = effect.value_mut();
        let step = if small_step { 1 } else { 10 };
        let adjusted = if increase {
          value.get().saturating_add(step)
        } else {
          value.get().saturating_sub(step)
        };
        *value = TwoDigits::new(adjusted.min(99)).unwrap();
      }
    }
    (Slot::OnlyEffect(_), _) => {}
  }
}

fn set_slot_bound(slot: &mut Slot, column: TrackColumn, maximum: bool, state: &AppState) {
  match (slot, column) {
    (Slot::Note(note), TrackColumn::Note) => {
      note.octave = Octave(if maximum { Note::MAX_OCTAVE } else { 0 });
      note.semitone = Semitone(if maximum { Note::MAX_SEMITONE } else { 0 });
    }
    (Slot::Note(note), TrackColumn::Instrument) => {
      note.instrument = if maximum {
        maximum_instrument(state)
      } else {
        InstrumentIndex(0)
      };
    }
    (Slot::Note(note), TrackColumn::Velocity) => {
      note.velocity = Velocity(if maximum { Velocity::MAX } else { 0 });
    }
    (slot, TrackColumn::Effect) => {
      if let Some(effect) = slot.effect_mut() {
        *effect.value_mut() = TwoDigits::new(if maximum { 99 } else { 0 }).unwrap();
      }
    }
    (Slot::OnlyEffect(_), _) => {}
  }
}

impl Transaction {
  pub fn events(&self) -> impl Iterator<Item = &Event> {
    self.events.iter()
  }

  pub(super) fn apply_to(&self, state: &mut AppState) -> Result<()> {
    for event in &self.events {
      // Each event must validate all fallible conditions before mutating state.
      match event {
        Event::SongTitleChanged { before, after } => {
          ensure!(
            state.song_title == *before,
            "Song title has changed since the edit was prepared"
          );
          state.song_title.clone_from(after);
        }
        Event::SlotChanged {
          target,
          pattern_title,
          before,
          after,
        } => {
          let pattern = state
            .patterns
            .get_mut(target.pattern_index)
            .ok_or_else(|| anyhow::anyhow!("Pattern index is out of bounds"))?;
          ensure!(
            pattern.title == *pattern_title,
            "Pattern has changed since the edit was prepared"
          );
          ensure!(
            target.row_index < pattern.num_rows.get(),
            "Row index is out of bounds"
          );
          ensure!(
            target.track_index < state.track_titles.len(),
            "Track index is out of bounds"
          );
          ensure!(
            pattern.get_slot(target.row_index, target.track_index) == *before,
            "Slot has changed since the edit was prepared"
          );
          if let Some(slot) = after {
            while pattern.tracks.len() <= target.track_index {
              pattern.tracks.push(Track { notes: vec![] });
            }
            pattern.set_slot(target.row_index, target.track_index, slot.clone());
          } else {
            pattern.clear_slot(target.row_index, target.track_index);
          }
        }
        Event::SequenceChanged { before, after } => {
          ensure!(
            SequenceDocument::from(&state.sequence) == *before,
            "Sequence has changed since the edit was prepared"
          );
          state.sequence.titles.clone_from(&after.titles);
          state.sequence.end_of_song = after.end_of_song;
          state.sequence.loop_region = after.loop_region;
        }
        Event::PatternChanged {
          index,
          before,
          after,
        } => match (before, after) {
          (None, Some(pattern)) => {
            ensure!(
              *index <= state.patterns.len(),
              "Pattern index is out of bounds"
            );
            ensure!(
              pattern_title_available(state, &pattern.title, None),
              "Pattern title already exists"
            );
            state.patterns.insert(*index, pattern.clone());
          }
          (Some(before), after) => {
            ensure!(
              state
                .patterns
                .get(*index)
                .is_some_and(|pattern| pattern_document_eq(pattern, before)),
              "Pattern has changed since the edit was prepared"
            );
            if let Some(after) = after {
              ensure!(
                pattern_title_available(state, &after.title, Some(*index)),
                "Pattern title already exists"
              );
              state.patterns[*index] = after.clone();
            } else {
              ensure!(state.patterns.len() > 1, "Cannot remove the last pattern");
              state
                .patterns
                .remove(*index)
                .expect("pattern count was checked");
            }
          }
          (None, None) => anyhow::bail!("Pattern event contains no change"),
        },
      }
    }
    Ok(())
  }
}

#[cfg(test)]
mod tests {
  use std::num::NonZero;

  use super::*;
  use crate::state::test_state;

  fn target(row_index: usize, track_index: usize) -> SlotTarget {
    SlotTarget {
      pattern_index: 0,
      row_index,
      track_index,
    }
  }

  #[test]
  fn command_records_change_and_replays_without_session_state() {
    let mut state = test_state();
    let snapshot = serde_json::to_string(&state).unwrap();
    let transaction = state
      .execute(Command::RenameSong {
        title: "  New song  ".to_owned(),
      })
      .unwrap()
      .unwrap();
    assert_eq!(
      transaction.events().collect::<Vec<_>>(),
      vec![&Event::SongTitleChanged {
        before: "Test song".to_owned(),
        after: "New song".to_owned(),
      }]
    );
    assert_eq!(state.song_title(), "New song");

    let mut replay: AppState = serde_json::from_str(&snapshot).unwrap();
    replay.focus.row_index = 42;
    replay.apply_transaction(&transaction).unwrap();
    assert_eq!(replay.song_title(), state.song_title());
    assert_eq!(replay.focus.row_index, 42);
  }

  #[test]
  fn invalid_and_unchanged_commands_do_not_change_state() {
    let mut state = test_state();
    assert!(
      state
        .execute(Command::RenameSong {
          title: "  Test song ".to_owned(),
        })
        .unwrap()
        .is_none()
    );
    assert!(
      state
        .execute(Command::RenameSong {
          title: "invalid@title".to_owned(),
        })
        .is_err()
    );
    assert_eq!(state.song_title(), "Test song");
  }

  #[test]
  fn stale_transaction_fails_without_applying_earlier_events() {
    let mut state = test_state();
    let transaction = Transaction {
      events: NonEmpty::from_vec(vec![
        Event::SongTitleChanged {
          before: "Test song".to_owned(),
          after: "First".to_owned(),
        },
        Event::SongTitleChanged {
          before: "Stale".to_owned(),
          after: "Second".to_owned(),
        },
      ])
      .unwrap(),
    };
    assert!(state.apply_transaction(&transaction).is_err());
    assert_eq!(state.song_title(), "Test song");
    assert!(!state.has_unsaved_changes());
  }

  #[test]
  fn slot_edits_replay_against_explicit_targets_and_preserve_effects() {
    let mut state = test_state();
    state.track_titles.push("Second track".to_owned());
    state.patterns[0].num_rows = NonZero::new(4).unwrap();
    let snapshot = serde_json::to_string(&state).unwrap();
    // Exercise effect-only and note slots through a complete edit sequence.
    let effect = Effect::Delay(TwoDigits::new(25).unwrap());
    let slot_target = target(3, 1);
    let mut transactions = Vec::new();
    for edit in [
      SlotEdit::SetEffect(Some(effect)),
      SlotEdit::SetNote(state.editor_settings.make_note(Semitone(4))),
      SlotEdit::SetEffectValue(TwoDigits::new(35).unwrap()),
      SlotEdit::RemoveNote,
      SlotEdit::Clear,
    ] {
      transactions.push(
        state
          .execute(Command::EditSlot {
            target: slot_target,
            edit,
          })
          .unwrap()
          .unwrap(),
      );
    }
    assert!(matches!(
      transactions[1].events().next().unwrap(),
      Event::SlotChanged {
        before: Some(Slot::OnlyEffect(previous)),
        after: Some(Slot::Note(note)),
        ..
      } if *previous == effect && note.effect == Some(effect)
    ));
    assert!(matches!(
      transactions[3].events().next().unwrap(),
      Event::SlotChanged {
        after: Some(Slot::OnlyEffect(Effect::Delay(value))),
        ..
      } if value.get() == 35
    ));

    // Replay into a loaded snapshot with different focus and implicit tracks.
    let mut replay: AppState = serde_json::from_str(&snapshot).unwrap();
    replay.focus.row_index = 1;
    replay.focus.track_index = 0;
    for transaction in &transactions {
      replay.apply_transaction(transaction).unwrap();
    }
    assert_eq!(
      serde_json::to_value(&replay.patterns).unwrap(),
      serde_json::to_value(&state.patterns).unwrap()
    );
    assert_eq!(replay.focus.row_index, 1);
    assert_eq!(replay.patterns[0].tracks.len(), 2);
    assert_eq!(replay.patterns[0].tracks[1].notes.len(), 4);
  }

  #[test]
  fn slot_noops_and_invalid_targets_do_not_materialize_storage() {
    let mut state = test_state();
    state.patterns[0].tracks.clear();
    let snapshot = serde_json::to_value(&state).unwrap();
    for edit in [
      SlotEdit::Clear,
      SlotEdit::RemoveNote,
      SlotEdit::SetEffect(None),
      SlotEdit::SetVelocity(Velocity(42)),
    ] {
      assert!(
        state
          .execute(Command::EditSlot {
            target: target(0, 0),
            edit
          })
          .unwrap()
          .is_none()
      );
    }
    for invalid_target in [
      target(1, 0),
      target(0, 1),
      SlotTarget {
        pattern_index: 1,
        ..target(0, 0)
      },
    ] {
      assert!(
        state
          .execute(Command::EditSlot {
            target: invalid_target,
            edit: SlotEdit::Clear
          })
          .is_err()
      );
    }
    assert_eq!(serde_json::to_value(&state).unwrap(), snapshot);
  }

  #[test]
  fn stale_slot_event_rejects_atomically_without_materializing_tracks() {
    let mut state = test_state();
    state.track_titles.push("Second track".to_owned());
    // The title event succeeds in isolation, but the following slot event is stale.
    let transaction = Transaction {
      events: NonEmpty::from_vec(vec![
        Event::SongTitleChanged {
          before: "Test song".to_owned(),
          after: "Changed".to_owned(),
        },
        Event::SlotChanged {
          target: target(0, 1),
          pattern_title: "Pattern".to_owned(),
          before: Some(Slot::OnlyEffect(Effect::Delay(TwoDigits::new(1).unwrap()))),
          after: None,
        },
      ])
      .unwrap(),
    };
    assert!(state.apply_transaction(&transaction).is_err());
    assert_eq!(state.song_title(), "Test song");
    assert_eq!(state.patterns[0].tracks.len(), 1);
  }

  #[test]
  fn slot_replay_rejects_changed_pattern_or_slot() {
    let mut state = test_state();
    let transaction = Command::EditSlot {
      target: target(0, 0),
      edit: SlotEdit::Clear,
    }
    .prepare(&state)
    .unwrap()
    .unwrap();
    state.patterns[0].title = "Different pattern".to_owned();
    assert!(state.apply_transaction(&transaction).is_err());
    state.patterns[0].title = "Pattern".to_owned();
    state.patterns[0].tracks[0].notes[0] = None;
    assert!(state.apply_transaction(&transaction).is_err());
    assert!(state.patterns[0].tracks[0].notes[0].is_none());
  }

  #[test]
  fn repeated_pattern_references_share_the_edited_slot_on_replay() {
    let mut state = test_state();
    let mut other = state.patterns[0].clone();
    other.title = "Other".to_owned();
    state.patterns.push(other);
    state.sequence.titles.push("Other".to_owned());
    state.sequence.titles.push("Pattern".to_owned());
    let snapshot = serde_json::to_string(&state).unwrap();
    state.sequence.focus_index = 2;
    let transaction = state
      .execute(Command::EditSlot {
        target: target(0, 0),
        edit: SlotEdit::Adjust {
          column: TrackColumn::Note,
          increase: true,
          small_step: true,
        },
      })
      .unwrap()
      .unwrap();

    let mut replay: AppState = serde_json::from_str(&snapshot).unwrap();
    replay.sequence.focus_index = 1;
    replay.focus.track_column = TrackColumn::Effect;
    replay.apply_transaction(&transaction).unwrap();
    assert_eq!(
      replay.patterns[0].get_note(0, 0).unwrap().semitone,
      Semitone(1)
    );
    assert_eq!(
      replay.patterns[1].get_note(0, 0).unwrap().semitone,
      Semitone(0)
    );
    assert_eq!(replay.sequence.focus_index, 1);
    replay.sequence.focus_index = 2;
    assert_eq!(
      replay
        .get_current_pattern()
        .get_note(0, 0)
        .unwrap()
        .semitone,
      Semitone(1)
    );
  }

  #[test]
  fn pattern_and_sequence_commands_replay_without_changing_focus() {
    let mut state = test_state();
    let snapshot = serde_json::to_string(&state).unwrap();
    // Include repeated references and both compound and single-event edits in one replay.
    let commands = [
      Command::InsertPattern { sequence_index: 0 },
      Command::EditSequence {
        index: 0,
        edit: SequenceEdit::Duplicate,
      },
      Command::EditSequence {
        index: 1,
        edit: SequenceEdit::MoveDown,
      },
      Command::DuplicatePattern { sequence_index: 1 },
      Command::RenamePattern {
        pattern_index: 0,
        title: "Renamed".to_owned(),
      },
      Command::EditSequence {
        index: 1,
        edit: SequenceEdit::ExtendLoop,
      },
      Command::DeletePattern { sequence_index: 0 },
      Command::EditSequence {
        index: 0,
        edit: SequenceEdit::MoveUp,
      },
      Command::EditSequence {
        index: 0,
        edit: SequenceEdit::Remove,
      },
    ];
    let transactions: Vec<_> = commands
      .into_iter()
      .filter_map(|command| state.execute(command).unwrap())
      .collect();
    let mut replay: AppState = serde_json::from_str(&snapshot).unwrap();
    // Neither sequence focus nor an unrelated pattern cursor may be replayed as document data.
    replay.focus.row_index = 42;
    for transaction in &transactions {
      replay.apply_transaction(transaction).unwrap();
      assert_eq!(replay.sequence.focus_index, 0);
      assert_eq!(replay.focus.row_index, 42);
    }
    assert_eq!(replay.patterns, state.patterns);
    assert_eq!(
      SequenceDocument::from(&replay.sequence),
      SequenceDocument::from(&state.sequence)
    );
    assert_eq!(replay.sequence.loop_region, None);
  }

  #[test]
  fn pattern_rename_is_atomic_when_sequence_has_changed() {
    let mut state = test_state();
    state.sequence.titles.push("Pattern".to_owned());
    state.sequence.end_of_song = 1;
    let transaction = Command::RenamePattern {
      pattern_index: 0,
      title: "Renamed".to_owned(),
    }
    .prepare(&state)
    .unwrap()
    .unwrap();
    state.sequence.titles.push("Pattern".to_owned());
    assert!(state.apply_transaction(&transaction).is_err());
    assert_eq!(state.patterns[0].title, "Pattern");
    assert!(state.sequence.titles.iter().all(|title| title == "Pattern"));
  }

  #[test]
  fn rename_updates_all_references_and_rejects_duplicate_titles() {
    let mut state = test_state();
    state.insert_new_pattern();
    state.sequence.titles.push("Pattern".to_owned());
    state.sequence.end_of_song = 2;
    let snapshot = serde_json::to_string(&state).unwrap();
    let transaction = state
      .execute(Command::RenamePattern {
        pattern_index: 0,
        title: "  Renamed  ".to_owned(),
      })
      .unwrap()
      .unwrap();
    assert_eq!(
      state
        .sequence
        .titles
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>(),
      vec!["Renamed", "New pattern", "Renamed"]
    );
    assert!(
      state
        .execute(Command::RenamePattern {
          pattern_index: 0,
          title: "New pattern".to_owned(),
        })
        .is_err()
    );
    let mut replay: AppState = serde_json::from_str(&snapshot).unwrap();
    assert!(!replay.has_unsaved_changes());
    replay.apply_transaction(&transaction).unwrap();
    assert!(replay.has_unsaved_changes());
    assert_eq!(replay.patterns, state.patterns);
    assert_eq!(replay.sequence.titles, state.sequence.titles);
  }

  #[test]
  fn loop_edits_replay_and_clear_on_pattern_deletion() {
    let mut state = test_state();
    state.insert_new_pattern();
    let snapshot = serde_json::to_string(&state).unwrap();
    let start = state
      .execute(Command::EditSequence {
        index: 0,
        edit: SequenceEdit::ExtendLoop,
      })
      .unwrap()
      .unwrap();
    let extend = state
      .execute(Command::EditSequence {
        index: 0,
        edit: SequenceEdit::ExtendLoop,
      })
      .unwrap()
      .unwrap();
    assert_eq!(state.sequence.loop_region, Some((0, 1)));
    let delete = state
      .execute(Command::DeletePattern { sequence_index: 1 })
      .unwrap()
      .unwrap();
    assert_eq!(state.sequence.loop_region, None);
    let mut replay: AppState = serde_json::from_str(&snapshot).unwrap();
    for transaction in [start, extend, delete] {
      replay.apply_transaction(&transaction).unwrap();
    }
    assert_eq!(
      SequenceDocument::from(&replay.sequence),
      SequenceDocument::from(&state.sequence)
    );
    assert_eq!(replay.patterns, state.patterns);
    assert!(
      state
        .execute(Command::EditSequence {
          index: 0,
          edit: SequenceEdit::ClearLoop
        })
        .unwrap()
        .is_none()
    );
  }

  #[test]
  fn sequence_and_pattern_commands_reject_invalid_edits_and_ignore_noops() {
    let mut state = test_state();
    let snapshot = serde_json::to_value(&state).unwrap();
    for command in [
      Command::EditSequence {
        index: 1,
        edit: SequenceEdit::Duplicate,
      },
      Command::EditSequence {
        index: 0,
        edit: SequenceEdit::MoveDown,
      },
      Command::EditSequence {
        index: 0,
        edit: SequenceEdit::Remove,
      },
      Command::DeletePattern { sequence_index: 0 },
      Command::RenamePattern {
        pattern_index: 0,
        title: "invalid@title".to_owned(),
      },
      Command::DuplicatePattern { sequence_index: 1 },
    ] {
      assert!(state.execute(command).is_err());
    }
    for command in [
      Command::EditSequence {
        index: 0,
        edit: SequenceEdit::MoveUp,
      },
      Command::EditSequence {
        index: 0,
        edit: SequenceEdit::ClearLoop,
      },
      Command::RenamePattern {
        pattern_index: 0,
        title: " Pattern ".to_owned(),
      },
    ] {
      assert!(state.execute(command).unwrap().is_none());
    }
    assert_eq!(serde_json::to_value(&state).unwrap(), snapshot);
  }

  fn state_with_two_sequence_entries() -> AppState {
    let mut state = test_state();
    state
      .execute(Command::EditSequence {
        index: 0,
        edit: SequenceEdit::Duplicate,
      })
      .unwrap();
    state
  }

  #[test]
  fn sequence_focus_moves_even_when_swapping_identical_titles_is_a_noop() {
    let mut state = state_with_two_sequence_entries();
    assert!(
      state
        .edit_focused_sequence(SequenceEdit::MoveDown)
        .unwrap()
        .is_none()
    );
    assert_eq!(state.sequence.focus_index, 1);
  }

  #[test]
  fn sequence_navigation_preserves_document_data() {
    let mut state = state_with_two_sequence_entries();
    let document = SequenceDocument::from(state.sequence());

    state.to_next_sequence_title();
    assert_eq!(state.sequence().focus_index, 1);
    state.to_previous_sequence_title();
    assert_eq!(state.sequence().focus_index, 0);
    state.to_last_sequence_title();
    assert_eq!(state.sequence().focus_index, 1);
    state.to_previous_sequence_page(1);
    assert_eq!(state.sequence().focus_index, 0);
    state.to_next_sequence_page(1);
    assert_eq!(state.sequence().focus_index, 1);
    state.to_first_sequence_title();
    assert_eq!(state.sequence().focus_index, 0);
    *state.sequence_focus_mut() = 1;
    assert_eq!(state.sequence().focus_index, 1);

    assert_eq!(SequenceDocument::from(state.sequence()), document);
  }

  #[test]
  fn sequence_focus_is_preserved_in_snapshots() {
    let mut state = state_with_two_sequence_entries();
    state.to_next_sequence_title();
    let document = SequenceDocument::from(state.sequence());

    let snapshot = serde_json::to_string(&state).unwrap();
    let loaded: AppState = serde_json::from_str(&snapshot).unwrap();
    assert_eq!(loaded.sequence().focus_index, 1);
    assert_eq!(SequenceDocument::from(loaded.sequence()), document);
  }
}
