use anyhow::{Result, ensure};
use nonempty::NonEmpty;

use super::AppState;
use super::instruments::InstrumentIndex;
use super::name::normalize_and_validate_name;
use super::pattern::{Effect, Note, Octave, Semitone, Slot, Track, TrackColumn, Velocity};
use crate::utils::{Adjustable, TwoDigits};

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
    }
  }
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
            pattern.remove_note(target.row_index, target.track_index);
          }
        }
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
}
