//! Edit commands, events, and reversible transactions.
//!
//! A [`Command`] describes an edit to a song, pattern slot, or sequence.
//! [`Command::prepare`] validates it against an [`AppState`] and produces a
//! [`Transaction`], or `None` if the document would not change. Transactions
//! contain one or more [`Event`]s with before and after values; their targets
//! use zero-based indices and do not depend on the editor's current focus.
//!
//! [`AppState::execute`] prepares and applies a command, while
//! [`AppState::apply_transaction`] applies an already prepared transaction.
//! Application is atomic and rejects stale before values. Successful edits enter
//! session-only undo history; [`Transaction::inverted`] reverses event order and
//! values for undo. Transactions also retain optional display, focus, and selection
//! context, which does not change the document events.
//! Consecutive adjustments in pattern-element edit mode are coalesced into a
//! single transaction, unless an intervening operation ends the group.
//!
//! A programmatic slot edit may not identify an occurrence of a repeated pattern.
//! Likewise, a transaction applied to another state cannot assume its saved
//! sequence index refers to the same occurrence. Such edits use a location only
//! when the pattern has a unique occurrence in the target state.

use anyhow::{Result, ensure};
use nonempty::NonEmpty;

use super::AppState;
use super::clipboard::ClipboardSlots;
use super::instruments::{InstrumentIndex, InstrumentState};
use super::name::normalize_and_validate_name;
use super::pattern::{
  Effect, Note, Octave, Pattern, PatternElementTarget, PatternSelection, Semitone, Slot, Track,
  TrackColumn, Velocity,
};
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
#[derive(Clone, Debug)]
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

/// An adjustment applied independently to each slot in an element target.
#[derive(Clone, Copy, Debug)]
pub enum ElementEdit {
  Adjust { increase: bool, small_step: bool },
  SetBound { maximum: bool },
}

/// How a rectangle changes its destination slots.
#[derive(Clone, Copy, Debug)]
pub enum RectangleEdit {
  Cut,
  Clear,
  Replace,
  Mix,
  /// Remove destination notes and note effects; source slots provide the dimensions.
  RemoveNotes,
}

/// A requested instrument state change.
#[derive(Clone, Copy, Debug)]
pub enum InstrumentStateEdit {
  Set(InstrumentState),
  ToggleMute,
  ToggleSolo,
}

/// An edit request, resolved against the current document before it is applied.
#[derive(Debug)]
pub enum Command {
  RenameSong {
    title: String,
  },
  EditInstrumentState {
    index: InstrumentIndex,
    edit: InstrumentStateEdit,
  },
  EditSlot {
    target: SlotTarget,
    edit: SlotEdit,
  },
  EditElements {
    target: PatternElementTarget,
    edit: ElementEdit,
  },
  EditRectangle {
    target: SlotTarget,
    slots: ClipboardSlots,
    edit: RectangleEdit,
  },
  EditSequence {
    index: usize,
    edit: SequenceEdit,
  },
  InsertPattern {
    sequence_index: usize,
  },
  DuplicatePattern {
    sequence_index: usize,
  },
  DeletePattern {
    sequence_index: usize,
  },
  RenamePattern {
    pattern_index: usize,
    title: String,
  },
  NormalizeVelocities,
}

/// A concrete document change, independent of editor focus and external effects.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
  SongTitleChanged {
    before: String,
    after: String,
  },
  InstrumentStateChanged {
    index: InstrumentIndex,
    before: InstrumentState,
    after: InstrumentState,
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
  description: &'static str,
  history_context: Option<String>,
  history_focus: Option<HistoryFocus>,
  history_selection: HistorySelection,
  events: NonEmpty<Event>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct HistorySelection {
  before: Option<SelectionSnapshot>,
  after: Option<SelectionSnapshot>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SelectionSnapshot {
  pub selection: PatternSelection,
  pub pattern_title: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum HistoryPosition {
  Sequence(usize),
  Slot {
    sequence_index: usize,
    pattern_title: String,
    target: SlotTarget,
  },
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct HistoryFocus {
  before: HistoryPosition,
  after: HistoryPosition,
}

impl Command {
  fn description(&self) -> &'static str {
    match self {
      Self::RenameSong { .. } => "Rename song",
      Self::EditInstrumentState { .. } => "Change instrument state",
      Self::EditSlot { edit, .. } => edit.description(),
      Self::EditElements { target, edit } => edit.slot_edit(target.column).description(),
      Self::EditRectangle { edit, .. } => match edit {
        RectangleEdit::Cut => "Cut slots",
        RectangleEdit::Clear => "Clear selected slots",
        RectangleEdit::Replace => "Paste slots",
        RectangleEdit::Mix => "Mix-paste slots",
        RectangleEdit::RemoveNotes => "Remove selected notes",
      },
      Self::EditSequence { edit, .. } => match edit {
        SequenceEdit::MoveUp => "Move sequence title up",
        SequenceEdit::MoveDown => "Move sequence title down",
        SequenceEdit::Duplicate => "Duplicate sequence title",
        SequenceEdit::Remove => "Remove sequence title",
        SequenceEdit::ExtendLoop => "Extend loop",
        SequenceEdit::ClearLoop => "Clear loop",
      },
      Self::InsertPattern { .. } => "Insert pattern",
      Self::DuplicatePattern { .. } => "Duplicate pattern",
      Self::DeletePattern { .. } => "Delete pattern",
      Self::RenamePattern { .. } => "Rename pattern",
      Self::NormalizeVelocities => "Normalize velocities",
    }
  }

  /// Validate the request and produce a transaction, or none for a no-op.
  pub fn prepare(self, state: &AppState) -> Result<Option<Transaction>> {
    let description = self.description();
    match self {
      Self::RenameSong { title } => {
        let after = normalize_and_validate_name("Song title", &title)?;
        if after == state.song_title {
          return Ok(None);
        }
        Ok(Some(Transaction {
          description,
          history_context: None,
          history_focus: None,
          history_selection: HistorySelection::default(),
          events: NonEmpty::new(Event::SongTitleChanged {
            before: state.song_title.clone(),
            after,
          }),
        }))
      }
      Self::EditInstrumentState { index, edit } => {
        let before = state
          .instruments
          .get(index)
          .ok_or_else(|| anyhow::anyhow!("Instrument index is out of bounds"))?
          .state;
        let after = match edit {
          InstrumentStateEdit::Set(state) => state,
          InstrumentStateEdit::ToggleMute if before == InstrumentState::Mute => InstrumentState::On,
          InstrumentStateEdit::ToggleMute => InstrumentState::Mute,
          InstrumentStateEdit::ToggleSolo if before == InstrumentState::Solo => InstrumentState::On,
          InstrumentStateEdit::ToggleSolo => InstrumentState::Solo,
        };
        Ok((before != after).then(|| {
          single_event(
            description,
            Event::InstrumentStateChanged {
              index,
              before,
              after,
            },
          )
        }))
      }
      Self::EditSlot { target, edit } => prepare_slot_edit(state, target, edit, description),
      Self::EditElements { target, edit } => {
        prepare_element_edit(state, target, edit.slot_edit(target.column), description)
      }
      Self::EditRectangle {
        target,
        slots,
        edit,
      } => prepare_rectangle_edit(state, target, &slots, edit, description),
      Self::EditSequence { index, edit } => prepare_sequence_edit(state, index, edit, description),
      Self::RenamePattern {
        pattern_index,
        title,
      } => prepare_pattern_rename(state, pattern_index, &title, description),
      Self::InsertPattern { sequence_index } | Self::DuplicatePattern { sequence_index } => {
        prepare_pattern_insertion(
          state,
          sequence_index,
          matches!(self, Self::DuplicatePattern { .. }),
          description,
        )
      }
      Self::DeletePattern { sequence_index } => {
        prepare_pattern_deletion(state, sequence_index, description)
      }
      Self::NormalizeVelocities => Ok(prepare_velocity_normalization(state, description)),
    }
  }
}

impl SlotEdit {
  fn description(&self) -> &'static str {
    match self {
      SlotEdit::SetNote(_) => "Set note",
      SlotEdit::RemoveNote => "Remove note",
      SlotEdit::Clear => "Clear slot",
      SlotEdit::Adjust { column, .. } => match column {
        TrackColumn::Note => "Adjust note",
        TrackColumn::Instrument => "Adjust instrument",
        TrackColumn::Velocity => "Adjust velocity",
        TrackColumn::Effect => "Adjust effect",
      },
      SlotEdit::SetBound { column, .. } => match column {
        TrackColumn::Note => "Set note limit",
        TrackColumn::Instrument => "Set instrument limit",
        TrackColumn::Velocity => "Set velocity limit",
        TrackColumn::Effect => "Set effect limit",
      },
      SlotEdit::SetInstrument(_) => "Set instrument",
      SlotEdit::SetVelocity(_) => "Set velocity",
      SlotEdit::SetEffect(_) => "Set effect",
      SlotEdit::SetEffectValue(_) => "Set effect value",
    }
  }
}

impl ElementEdit {
  fn slot_edit(self, column: TrackColumn) -> SlotEdit {
    match self {
      Self::Adjust {
        increase,
        small_step,
      } => SlotEdit::Adjust {
        column,
        increase,
        small_step,
      },
      Self::SetBound { maximum } => SlotEdit::SetBound { column, maximum },
    }
  }
}

pub(super) fn prepare_rectangle_transaction(
  state: &AppState,
  target: SlotTarget,
  slots: ClipboardSlots,
  edit: RectangleEdit,
) -> Result<Option<Transaction>> {
  let mut transaction = Command::EditRectangle {
    target,
    slots,
    edit,
  }
  .prepare(state)?;
  if let Some(transaction) = &mut transaction {
    transaction.set_cursor_history_focus(state);
  }
  Ok(transaction)
}

fn pattern_for_slot_target(state: &AppState, target: SlotTarget) -> Result<&Pattern> {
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
  Ok(pattern)
}

fn slot_history_context(state: &AppState, pattern: &Pattern, target: SlotTarget) -> String {
  format!(
    "{} / {} / row {}",
    pattern.title,
    state.track_titles[target.track_index],
    target.row_index + 1
  )
}

fn prepare_rectangle_edit(
  state: &AppState,
  target: SlotTarget,
  slots: &ClipboardSlots,
  edit: RectangleEdit,
  description: &'static str,
) -> Result<Option<Transaction>> {
  let pattern = pattern_for_slot_target(state, target)?;
  let mut events = Vec::new();
  // Clip against logical track titles rather than sparse pattern storage.
  for (row_offset, row) in slots
    .rows()
    .iter()
    .take(pattern.num_rows.get() - target.row_index)
    .enumerate()
  {
    for (track_offset, source) in row
      .iter()
      .take(state.track_titles.len() - target.track_index)
      .enumerate()
    {
      if matches!(edit, RectangleEdit::Mix) && source.is_none() {
        continue;
      }
      let slot_target = SlotTarget {
        row_index: target.row_index + row_offset,
        track_index: target.track_index + track_offset,
        ..target
      };
      let before = pattern.get_slot(slot_target.row_index, slot_target.track_index);
      let after = match edit {
        RectangleEdit::Cut | RectangleEdit::Clear => None,
        RectangleEdit::RemoveNotes => {
          let mut after = before.clone();
          SlotEdit::RemoveNote.apply(&mut after, state);
          // Unlike focused-note deletion, selection deletion also removes
          // note effects from effect-only slots.
          if matches!(after, Some(Slot::OnlyEffect(Effect::Note(_)))) {
            after = None;
          }
          after
        }
        RectangleEdit::Replace | RectangleEdit::Mix => source.clone(),
      };
      if before != after {
        events.push(Event::SlotChanged {
          target: slot_target,
          pattern_title: pattern.title.clone(),
          before,
          after,
        });
      }
    }
  }
  Ok((!events.is_empty()).then(|| {
    transaction(description, events)
      .with_history_context(slot_history_context(state, pattern, target))
  }))
}

fn prepare_sequence_edit(
  state: &AppState,
  index: usize,
  edit: SequenceEdit,
  description: &'static str,
) -> Result<Option<Transaction>> {
  let sequence = edit_sequence(&state.sequence, index, edit)?;
  Ok(sequence_event(&state.sequence, &sequence).map(|event| {
    let transaction = single_event(description, event);
    if matches!(edit, SequenceEdit::ClearLoop) {
      return transaction;
    }

    // Soft removal moves a unique title to the end of the pool instead of deleting it.
    let after_index = if matches!(edit, SequenceEdit::Remove)
      && unique_sequence_index(state, &state.sequence.titles[index]).is_some()
    {
      sequence.titles.len() - 1
    } else {
      sequence.focus_index
    };
    transaction
      .with_history_context(sequence_context(state, index))
      .with_history_focus(
        HistoryPosition::Sequence(index),
        HistoryPosition::Sequence(after_index),
      )
  }))
}

fn prepare_slot_edit(
  state: &AppState,
  target: SlotTarget,
  edit: SlotEdit,
  description: &'static str,
) -> Result<Option<Transaction>> {
  let pattern = pattern_for_slot_target(state, target)?;
  let Some(event) = slot_edit_event(state, pattern, target, &edit) else {
    return Ok(None);
  };
  let mut transaction = single_event(description, event)
    .with_history_context(slot_history_context(state, pattern, target));
  if let Some(index) = unique_sequence_index(state, &pattern.title) {
    transaction.set_slot_history_focus(index);
  }
  Ok(Some(transaction))
}

fn slot_edit_event(
  state: &AppState,
  pattern: &Pattern,
  target: SlotTarget,
  edit: &SlotEdit,
) -> Option<Event> {
  let before = pattern.get_slot(target.row_index, target.track_index);
  let mut after = before.clone();
  edit.clone().apply(&mut after, state);
  (before != after).then(|| Event::SlotChanged {
    target,
    pattern_title: pattern.title.clone(),
    before,
    after,
  })
}

fn prepare_element_edit(
  state: &AppState,
  target: PatternElementTarget,
  edit: SlotEdit,
  description: &'static str,
) -> Result<Option<Transaction>> {
  let title = state
    .sequence
    .titles
    .get(target.slots.sequence_index)
    .ok_or_else(|| anyhow::anyhow!("Sequence index is out of bounds"))?;
  let pattern_index = state
    .patterns
    .iter()
    .position(|pattern| &pattern.title == title)
    .ok_or_else(|| anyhow::anyhow!("Sequence pattern does not exist"))?;
  let cursor = SlotTarget {
    pattern_index,
    row_index: target.slots.cursor.row_index,
    track_index: target.slots.cursor.track_index,
  };
  let pattern = pattern_for_slot_target(state, cursor)?;
  pattern_for_slot_target(
    state,
    SlotTarget {
      row_index: target.slots.anchor.row_index,
      track_index: target.slots.anchor.track_index,
      ..cursor
    },
  )?;

  let mut events = Vec::new();
  for row_index in target.slots.rows() {
    for track_index in target.slots.tracks() {
      if let Some(event) = slot_edit_event(
        state,
        pattern,
        SlotTarget {
          row_index,
          track_index,
          ..cursor
        },
        &edit,
      ) {
        events.push(event);
      }
    }
  }
  Ok((!events.is_empty()).then(|| {
    let position = HistoryPosition::Slot {
      sequence_index: target.slots.sequence_index,
      pattern_title: pattern.title.clone(),
      target: cursor,
    };
    transaction(description, events)
      .with_history_context(slot_history_context(state, pattern, cursor))
      .with_history_focus(position.clone(), position)
  }))
}

fn unique_sequence_index(state: &AppState, title: &str) -> Option<usize> {
  let mut matches = state
    .sequence
    .titles
    .iter()
    .enumerate()
    .filter(|(_, candidate)| *candidate == title);
  let (index, _) = matches.next()?;
  matches.next().is_none().then_some(index)
}

fn sequence_context(state: &AppState, index: usize) -> String {
  format!("sequence {}: {}", index + 1, state.sequence.titles[index])
}

fn prepare_velocity_normalization(
  state: &AppState,
  description: &'static str,
) -> Option<Transaction> {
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
  NonEmpty::from_vec(events).map(|events| {
    let count = events.len();
    Transaction {
      description,
      history_context: Some(format!(
        "{count} {}",
        if count == 1 { "slot" } else { "slots" }
      )),
      history_focus: None,
      history_selection: HistorySelection::default(),
      events,
    }
  })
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
  description: &'static str,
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
  let mut transaction =
    transaction(description, events).with_history_context(pattern.title.clone());
  if let Some(index) = unique_sequence_index(state, &pattern.title) {
    transaction.set_sequence_history_focus(index);
  }
  Ok(Some(transaction))
}

fn prepare_pattern_insertion(
  state: &AppState,
  sequence_index: usize,
  duplicate: bool,
  description: &'static str,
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
  Ok(Some(
    pattern_sequence_transaction(
      state,
      &sequence,
      description,
      Event::PatternChanged {
        index: state.patterns.len(),
        before: None,
        after: Some(pattern),
      },
    )
    .with_history_context(format!("after {}", sequence_context(state, sequence_index)))
    .with_history_focus(
      HistoryPosition::Sequence(sequence_index),
      HistoryPosition::Sequence(sequence_index + 1),
    ),
  ))
}

fn prepare_pattern_deletion(
  state: &AppState,
  sequence_index: usize,
  description: &'static str,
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
  let after_index = state
    .sequence
    .titles
    .iter()
    .take(sequence_index)
    .filter(|other| *other != title)
    .count();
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
  Ok(Some(
    pattern_sequence_transaction(
      state,
      &sequence,
      description,
      Event::PatternChanged {
        index: pattern_index,
        before: Some(state.patterns[pattern_index].clone()),
        after: None,
      },
    )
    .with_history_context(sequence_context(state, sequence_index))
    .with_history_focus(
      HistoryPosition::Sequence(sequence_index),
      HistoryPosition::Sequence(after_index.min(sequence.titles.len() - 1)),
    ),
  ))
}

fn pattern_sequence_transaction(
  state: &AppState,
  sequence: &Sequence,
  description: &'static str,
  pattern: Event,
) -> Transaction {
  transaction(
    description,
    vec![
      pattern,
      sequence_event(&state.sequence, sequence).expect("pattern edit must change the sequence"),
    ],
  )
}

fn single_event(description: &'static str, event: Event) -> Transaction {
  Transaction {
    description,
    history_context: None,
    history_focus: None,
    history_selection: HistorySelection::default(),
    events: NonEmpty::new(event),
  }
}

fn transaction(description: &'static str, events: Vec<Event>) -> Transaction {
  Transaction {
    description,
    history_context: None,
    history_focus: None,
    history_selection: HistorySelection::default(),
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
          *slot = match note.effect {
            Some(effect @ Effect::Song(_)) => Some(Slot::OnlyEffect(effect)),
            _ => None,
          };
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
  /// Merge consecutive edits to the same element target.
  ///
  /// Returns `None` if the edits cannot be merged, or whether the merged edit
  /// restores the original value.
  pub(super) fn merge_slot_edit(&mut self, next: &Self) -> Option<bool> {
    if self.history_focus != next.history_focus
      || self.history_selection.after != next.history_selection.before
    {
      return None;
    }

    // Merge on a copy so a stale or incompatible event cannot partially change history.
    let mut events: Vec<Event> = self.events.iter().cloned().collect();
    if events
      .iter()
      .any(|event| !matches!(event, Event::SlotChanged { .. }))
    {
      return None;
    }
    for event in &next.events {
      let Event::SlotChanged {
        target: next_target,
        pattern_title: next_title,
        before: next_before,
        after: next_after,
      } = event
      else {
        return None;
      };
      if let Some(Event::SlotChanged {
        pattern_title,
        after,
        ..
      }) = events
        .iter_mut()
        .find(|event| matches!(event, Event::SlotChanged { target, .. } if target == next_target))
      {
        if pattern_title != next_title || after != next_before {
          return None;
        }
        *after = next_after.clone();
      } else {
        events.push(event.clone());
      }
    }
    // A slot omitted here can be added again later with its original value as before.
    events
      .retain(|event| matches!(event, Event::SlotChanged { before, after, .. } if before != after));
    if let Some(events) = NonEmpty::from_vec(events) {
      self.events = events;
      self.history_selection.after = next.history_selection.after.clone();
      Some(false)
    } else {
      Some(true)
    }
  }

  fn with_history_context(mut self, context: String) -> Self {
    self.history_context = Some(context);
    self
  }

  fn with_history_focus(mut self, before: HistoryPosition, after: HistoryPosition) -> Self {
    self.history_focus = Some(HistoryFocus { before, after });
    self
  }

  pub(super) fn set_sequence_history_focus(&mut self, index: usize) {
    self.set_unchanged_history_focus(HistoryPosition::Sequence(index));
  }

  fn set_unchanged_history_focus(&mut self, position: HistoryPosition) {
    self.history_focus = Some(HistoryFocus {
      before: position.clone(),
      after: position,
    });
  }

  pub(super) fn set_slot_history_focus(&mut self, sequence_index: usize) {
    if let Event::SlotChanged {
      target,
      pattern_title,
      ..
    } = &self.events.head
    {
      self.set_unchanged_history_focus(HistoryPosition::Slot {
        sequence_index,
        pattern_title: pattern_title.clone(),
        target: *target,
      });
    }
  }

  // The cursor can differ from both the rectangle origin and every changed slot.
  pub(super) fn set_cursor_history_focus(&mut self, state: &AppState) {
    self.set_unchanged_history_focus(HistoryPosition::Slot {
      sequence_index: state.sequence.focus_index,
      pattern_title: state.get_current_pattern().title.clone(),
      target: SlotTarget {
        pattern_index: state.get_current_pattern_index(),
        row_index: state.focus.row_index,
        track_index: state.focus.track_index,
      },
    });
  }

  // UI slot edits record the focused sequence occurrence and do not use this path.
  // A transaction applied through the public API may come from another sequence,
  // so its saved index is unreliable. If the pattern is repeated or absent here,
  // leave focus unchanged rather than guessing which occurrence was edited. Keep
  // the saved cursor position: it need not be the first (or any) changed slot.
  pub(super) fn reconcile_external_slot_focus(&mut self, state: &AppState) {
    let Some(HistoryFocus {
      before: HistoryPosition::Slot {
        pattern_title,
        target,
        ..
      },
      ..
    }) = &self.history_focus
    else {
      return;
    };
    if let Some(index) = unique_sequence_index(state, pattern_title) {
      self.set_unchanged_history_focus(HistoryPosition::Slot {
        sequence_index: index,
        pattern_title: pattern_title.clone(),
        target: *target,
      });
    } else {
      self.history_focus = None;
    }
  }

  pub(super) fn history_position(&self, undo: bool) -> Option<&HistoryPosition> {
    self
      .history_focus
      .as_ref()
      .map(|focus| if undo { &focus.before } else { &focus.after })
  }

  pub(super) fn set_history_selection(
    &mut self,
    before: Option<SelectionSnapshot>,
    after: Option<SelectionSnapshot>,
  ) {
    self.history_selection = HistorySelection { before, after };
  }

  pub(super) fn set_history_selection_after(&mut self, after: Option<SelectionSnapshot>) {
    self.history_selection.after = after;
  }

  pub(super) fn history_selection(&self, undo: bool) -> Option<&SelectionSnapshot> {
    if undo {
      self.history_selection.before.as_ref()
    } else {
      self.history_selection.after.as_ref()
    }
  }

  pub(crate) fn has_history_focus(&self) -> bool {
    self.history_focus.is_some()
      || self.history_selection.before.is_some()
      || self.history_selection.after.is_some()
  }

  pub(crate) fn history_focus_unavailable(&self, state: &AppState, undo: bool) -> bool {
    (self.history_focus.is_none()
      && self.history_selection(undo).is_none_or(|snapshot| {
        state.pattern_selection() != Some(snapshot.selection)
          || state.get_current_pattern().title != snapshot.pattern_title
      }))
      || matches!(
        self.history_position(undo),
        Some(HistoryPosition::Slot { sequence_index, pattern_title, .. })
          if state.sequence.titles.get(*sequence_index) != Some(pattern_title)
      )
  }

  /// Describe the command that originated this transaction.
  pub fn description(&self) -> &str {
    self.description
  }

  /// Context captured when the edit was prepared, for display in history.
  pub fn history_context(&self) -> Option<&str> {
    self.history_context.as_deref()
  }

  pub fn events(&self) -> impl Iterator<Item = &Event> {
    self.events.iter()
  }

  /// Reverse the event order and swap each event's expected and resulting values.
  pub fn inverted(&self) -> Self {
    let events = self
      .events
      .iter()
      .rev()
      .map(|event| {
        let mut event = event.clone();
        match &mut event {
          Event::SongTitleChanged { before, after } => std::mem::swap(before, after),
          Event::InstrumentStateChanged { before, after, .. } => std::mem::swap(before, after),
          Event::SlotChanged { before, after, .. } => std::mem::swap(before, after),
          Event::SequenceChanged { before, after } => std::mem::swap(before, after),
          Event::PatternChanged { before, after, .. } => std::mem::swap(before, after),
        }
        event
      })
      .collect();
    Self {
      history_context: self.history_context.clone(),
      history_focus: self.history_focus.as_ref().map(|focus| HistoryFocus {
        before: focus.after.clone(),
        after: focus.before.clone(),
      }),
      history_selection: HistorySelection {
        before: self.history_selection.after.clone(),
        after: self.history_selection.before.clone(),
      },
      ..transaction(self.description, events)
    }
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
        Event::InstrumentStateChanged {
          index,
          before,
          after,
        } => {
          let instrument = state
            .instruments
            .get_mut(*index)
            .ok_or_else(|| anyhow::anyhow!("Instrument index is out of bounds"))?;
          ensure!(
            instrument.state == *before,
            "Instrument state has changed since the edit was prepared"
          );
          instrument.state = *after;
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
  use crate::state::instruments::{InstrumentMetadata, InstrumentName, Instruments};
  use crate::state::pattern::{NoteEffect, PatternPosition, PatternSelection, SongEffect};
  use crate::state::test_state;

  fn target(row_index: usize, track_index: usize) -> SlotTarget {
    SlotTarget {
      pattern_index: 0,
      row_index,
      track_index,
    }
  }

  fn element_fixture(reverse: bool) -> (AppState, PatternElementTarget) {
    let mut state = test_state();
    state.track_titles.push("Second track".to_owned());
    state.patterns[0].num_rows = NonZero::new(3).unwrap();
    state.instruments = Instruments::DirectMapped(vec![
      InstrumentMetadata {
        name: InstrumentName("Layered".to_owned()),
        state: Default::default(),
        velocity_boundaries: vec![0.4, 0.8],
      },
      InstrumentMetadata {
        name: InstrumentName("Direct".to_owned()),
        state: Default::default(),
        velocity_boundaries: vec![],
      },
    ]);
    let mut first = state.patterns[0].get_note(0, 0).unwrap();
    first.velocity = Velocity(50);
    first.effect = Some(Effect::Note(NoteEffect::Delay(TwoDigits::new(99).unwrap())));
    let mut second = first.clone();
    second.instrument = InstrumentIndex(1);
    second.velocity = Velocity(50);
    second.effect = None;
    state.patterns[0].tracks = vec![
      Track {
        notes: vec![
          Some(Slot::Note(first)),
          None,
          Some(Slot::OnlyEffect(Effect::Song(SongEffect::SetTempo(
            TwoDigits::new(20).unwrap(),
          )))),
        ],
      },
      Track {
        notes: vec![Some(Slot::Note(second)), None, None],
      },
    ];
    let first = PatternPosition {
      row_index: 0,
      track_index: 0,
    };
    let last = PatternPosition {
      row_index: 2,
      track_index: 1,
    };
    let slots = PatternSelection {
      anchor: if reverse { last } else { first },
      cursor: if reverse { first } else { last },
      sequence_index: 0,
    };
    (
      state,
      PatternElementTarget {
        column: TrackColumn::Note,
        slots,
      },
    )
  }

  #[test]
  fn instrument_state_toggles_are_individual_undoable_edits() {
    for instruments in [
      serde_json::json!({"DirectMapped": [
        {"name": "A", "velocity_boundaries": []}
      ]}),
      serde_json::json!({"CustomMapped": [
        {"name": "A", "velocity_boundaries": [], "auto_stop_note": false, "mappings": []}
      ]}),
    ] {
      let mut state = test_state();
      state.instruments = serde_json::from_value(instruments).unwrap();
      let index = InstrumentIndex(0);
      for (edit, expected) in [
        (InstrumentStateEdit::ToggleMute, InstrumentState::Mute),
        (InstrumentStateEdit::ToggleMute, InstrumentState::On),
        (InstrumentStateEdit::ToggleSolo, InstrumentState::Solo),
        (InstrumentStateEdit::ToggleSolo, InstrumentState::On),
        (InstrumentStateEdit::ToggleMute, InstrumentState::Mute),
        (InstrumentStateEdit::ToggleSolo, InstrumentState::Solo),
        (InstrumentStateEdit::ToggleMute, InstrumentState::Mute),
      ] {
        let before = state.instruments.get(index).unwrap().state;
        let history_len = state.undo_history().len();
        let transaction = state
          .execute(Command::EditInstrumentState { index, edit })
          .unwrap()
          .unwrap();
        assert_eq!(
          transaction.events().collect::<Vec<_>>(),
          vec![&Event::InstrumentStateChanged {
            index,
            before,
            after: expected,
          }]
        );
        assert_eq!(state.undo_history().len(), history_len + 1);
        assert!(state.has_unsaved_changes());
        assert_eq!(state.instruments.get(index).unwrap().state, expected);
        assert!(state.undo().unwrap());
        assert_eq!(state.instruments.get(index).unwrap().state, before);
        assert!(state.redo().unwrap());
        assert_eq!(state.instruments.get(index).unwrap().state, expected);
      }

      let directory = tempfile::tempdir().unwrap();
      let path = directory.path().join("song.json");
      state.save_to_file(&path).unwrap();
      assert!(!state.has_unsaved_changes());
      let loaded = AppState::load_from_file(&path).unwrap();
      assert_eq!(
        loaded.instruments.get(index).unwrap().state,
        InstrumentState::Mute
      );
      assert!(state.undo().unwrap());
      assert!(state.has_unsaved_changes());
    }
  }

  #[test]
  fn instrument_no_ops_and_invalid_requests_end_slot_groups() {
    for invalid in [false, true] {
      let (mut state, mut target) = element_fixture(false);
      target.column = TrackColumn::Velocity;
      let up = ElementEdit::Adjust {
        increase: true,
        small_step: true,
      };
      grouped_element_edit(&mut state, target, up);
      let undo = state.undo_history().to_vec();
      let redo = state.redo_history().to_vec();
      let result = state.execute(Command::EditInstrumentState {
        index: InstrumentIndex(if invalid { 255 } else { 0 }),
        edit: InstrumentStateEdit::Set(InstrumentState::On),
      });
      if invalid {
        assert!(result.is_err());
      } else {
        assert!(result.unwrap().is_none());
      }
      assert_eq!(state.undo_history(), undo);
      assert_eq!(state.redo_history(), redo);
      assert!(state.history.slot_edit_group.is_none());
      grouped_element_edit(&mut state, target, up);
      assert!(state.redo_history().is_empty());
      assert_eq!(state.undo_history().len(), undo.len() + 1);
    }
  }

  #[test]
  fn instrument_no_ops_and_invalid_requests_preserve_redo_and_clean_state() {
    let (mut state, _) = element_fixture(false);
    let index = InstrumentIndex(0);
    assert!(
      state
        .execute(Command::EditInstrumentState {
          index,
          edit: InstrumentStateEdit::Set(InstrumentState::On),
        })
        .unwrap()
        .is_none()
    );
    assert!(!state.has_unsaved_changes());
    state
      .execute(Command::EditInstrumentState {
        index,
        edit: InstrumentStateEdit::ToggleMute,
      })
      .unwrap();
    assert!(state.undo().unwrap());
    assert!(
      state
        .execute(Command::EditInstrumentState {
          index,
          edit: InstrumentStateEdit::Set(InstrumentState::On),
        })
        .unwrap()
        .is_none()
    );
    assert!(
      state
        .execute(Command::EditInstrumentState {
          index: InstrumentIndex(255),
          edit: InstrumentStateEdit::ToggleMute,
        })
        .is_err()
    );
    assert_eq!(state.redo_history().len(), 1);
    state
      .execute(Command::EditInstrumentState {
        index,
        edit: InstrumentStateEdit::ToggleSolo,
      })
      .unwrap();
    assert!(state.redo_history().is_empty());
  }

  #[test]
  fn stale_instrument_events_reject_compound_edits_atomically() {
    let (mut state, _) = element_fixture(false);
    let index = InstrumentIndex(0);
    let stale = Command::EditInstrumentState {
      index,
      edit: InstrumentStateEdit::ToggleMute,
    }
    .prepare(&state)
    .unwrap()
    .unwrap();
    state
      .execute(Command::EditInstrumentState {
        index,
        edit: InstrumentStateEdit::ToggleSolo,
      })
      .unwrap();
    let compound = transaction(
      "Stale instrument edit",
      vec![
        Event::SongTitleChanged {
          before: state.song_title.clone(),
          after: "Changed".to_owned(),
        },
        stale.events().next().unwrap().clone(),
      ],
    );
    let title = state.song_title.clone();
    let undo = state.undo_history().to_vec();
    assert!(state.apply_transaction(&stale).is_err());
    assert!(state.apply_transaction(&compound).is_err());
    assert_eq!(state.song_title, title);
    assert_eq!(
      state.instruments.get(index).unwrap().state,
      InstrumentState::Solo
    );
    assert_eq!(state.undo_history(), undo);
  }

  #[test]
  fn element_preparation_matches_independent_slot_edits() {
    let operations = [
      ElementEdit::Adjust {
        increase: true,
        small_step: true,
      },
      ElementEdit::Adjust {
        increase: false,
        small_step: true,
      },
      ElementEdit::Adjust {
        increase: true,
        small_step: false,
      },
      ElementEdit::Adjust {
        increase: false,
        small_step: false,
      },
      ElementEdit::SetBound { maximum: false },
      ElementEdit::SetBound { maximum: true },
    ];
    for reverse in [false, true] {
      for column in [
        TrackColumn::Note,
        TrackColumn::Instrument,
        TrackColumn::Velocity,
        TrackColumn::Effect,
      ] {
        for edit in operations {
          let (state, mut selection) = element_fixture(reverse);
          selection.column = column;
          let actual = Command::EditElements {
            target: selection,
            edit,
          }
          .prepare(&state)
          .unwrap();
          let mut expected = Vec::new();
          for row in 0..3 {
            for track in 0..2 {
              if let Some(transaction) = (Command::EditSlot {
                target: target(row, track),
                edit: edit.slot_edit(column),
              })
              .prepare(&state)
              .unwrap()
              {
                expected.extend(transaction.events().cloned());
              }
            }
          }
          let actual_events = actual
            .iter()
            .flat_map(|transaction| transaction.events().cloned())
            .collect::<Vec<_>>();
          assert_eq!(
            actual_events, expected,
            "{column:?} {edit:?} reverse={reverse}"
          );
        }
      }
    }
  }

  #[test]
  fn element_edit_undo_restores_cursor_occurrence() {
    let (mut state, mut target) = element_fixture(false);
    state.sequence.titles.push("Pattern".to_owned());
    state.sequence.focus_index = 1;
    state.focus.row_index = 2;
    state.focus.track_index = 1;
    target.slots.sequence_index = 1;
    target.column = TrackColumn::Velocity;
    let transaction = state
      .execute(Command::EditElements {
        target,
        edit: ElementEdit::Adjust {
          increase: true,
          small_step: true,
        },
      })
      .unwrap()
      .unwrap();
    assert_eq!(transaction.events().count(), 2);
    assert_eq!(
      state.patterns[0].get_note(0, 0).unwrap().velocity,
      Velocity(60)
    );
    assert_eq!(
      state.patterns[0].get_note(0, 1).unwrap().velocity,
      Velocity(51)
    );

    state.sequence.focus_index = 0;
    state.focus.row_index = 0;
    state.focus.track_index = 0;
    assert!(state.undo().unwrap());
    assert_eq!(state.sequence.focus_index, 1);
    assert_eq!((state.focus.row_index, state.focus.track_index), (2, 1));
    assert_eq!(
      state.patterns[0].get_note(0, 0).unwrap().velocity,
      Velocity(50)
    );
    assert!(state.redo().unwrap());
    assert_eq!(
      state.patterns[0].get_note(0, 1).unwrap().velocity,
      Velocity(51)
    );
  }

  fn grouped_element_edit(state: &mut AppState, target: PatternElementTarget, edit: ElementEdit) {
    state.begin_slot_edit_group();
    if let Some(mut transaction) = (Command::EditElements { target, edit })
      .prepare(state)
      .unwrap()
    {
      state
        .apply_grouped_slot_edit(&mut transaction, target)
        .unwrap();
    }
  }

  #[test]
  fn grouped_element_edits_merge_changing_slot_sets_and_restore_cursor() {
    let (mut state, mut target) = element_fixture(false);
    state.instruments = Instruments::DirectMapped(vec![]);
    let mut first = state.patterns[0].get_note(0, 0).unwrap();
    first.velocity = Velocity(98);
    let mut second = state.patterns[0].get_note(0, 1).unwrap();
    second.velocity = Velocity(99);
    state.patterns[0].tracks[0].notes[0] = Some(Slot::Note(first));
    state.patterns[0].tracks[1].notes[0] = Some(Slot::Note(second));
    state.sequence.titles.push("Pattern".to_owned());
    state.sequence.focus_index = 1;
    state.focus.row_index = 2;
    state.focus.track_index = 1;
    target.slots.sequence_index = 1;
    target.column = TrackColumn::Velocity;
    let original = state.patterns[0].clone();
    let up = ElementEdit::Adjust {
      increase: true,
      small_step: true,
    };
    let down = ElementEdit::Adjust {
      increase: false,
      small_step: true,
    };

    // The second slot starts at the limit: each direction changes a different
    // subset after the first slot returns to its original velocity.
    grouped_element_edit(&mut state, target, up);
    assert_eq!(state.undo_history()[0].events().count(), 1);
    grouped_element_edit(&mut state, target, down);
    assert_eq!(state.undo_history().len(), 1);
    assert_eq!(state.undo_history()[0].events().count(), 1);
    grouped_element_edit(&mut state, target, up);
    assert_eq!(state.undo_history().len(), 1);
    assert_eq!(state.undo_history()[0].events().count(), 1);
    let changed = state.patterns[0].clone();

    state.sequence.focus_index = 0;
    state.focus.row_index = 0;
    state.focus.track_index = 0;
    assert!(state.undo().unwrap());
    assert_eq!(state.patterns[0], original);
    assert_eq!(state.sequence.focus_index, 1);
    assert_eq!((state.focus.row_index, state.focus.track_index), (2, 1));
    assert!(state.redo().unwrap());
    assert_eq!(state.patterns[0], changed);
  }

  #[test]
  fn grouped_element_edits_drop_net_zero_and_handle_redo_branching() {
    let (mut state, mut target) = element_fixture(true);
    target.column = TrackColumn::Note;
    let original = state.patterns[0].clone();
    let up = ElementEdit::Adjust {
      increase: true,
      small_step: true,
    };
    let down = ElementEdit::Adjust {
      increase: false,
      small_step: true,
    };
    state.rename_song("Earlier".to_owned()).unwrap();

    grouped_element_edit(&mut state, target, up);
    assert_eq!(state.undo_history()[1].events().count(), 2);
    grouped_element_edit(&mut state, target, down);
    assert_eq!(state.patterns[0], original);
    assert_eq!(state.undo_history().len(), 1);
    grouped_element_edit(&mut state, target, up);
    assert_eq!(state.undo_history().len(), 2);
    assert!(state.undo().unwrap());
    assert_eq!(state.patterns[0], original);
    assert_eq!(state.redo_history().len(), 1);

    // A no-op keeps redo, while a changed edit creates a new branch.
    let empty_target = PatternElementTarget {
      slots: PatternSelection {
        anchor: PatternPosition {
          row_index: 1,
          track_index: 0,
        },
        cursor: PatternPosition {
          row_index: 1,
          track_index: 0,
        },
        ..target.slots
      },
      ..target
    };
    grouped_element_edit(&mut state, empty_target, up);
    assert_eq!(state.redo_history().len(), 1);
    grouped_element_edit(&mut state, target, up);
    assert!(state.redo_history().is_empty());
  }

  #[test]
  fn grouped_element_edits_separate_changed_targets() {
    let (mut state, mut target) = element_fixture(false);
    target.column = TrackColumn::Note;
    let up = ElementEdit::Adjust {
      increase: true,
      small_step: true,
    };
    grouped_element_edit(&mut state, target, up);
    let first = state.patterns[0].clone();
    target.slots.anchor.track_index = 1;
    grouped_element_edit(&mut state, target, up);
    assert_eq!(state.undo_history().len(), 2);
    assert!(state.undo().unwrap());
    assert_eq!(state.patterns[0], first);
  }

  #[test]
  fn stale_element_edit_rolls_back_earlier_slot_changes() {
    let (mut state, mut target) = element_fixture(false);
    target.column = TrackColumn::Velocity;
    let stale = Command::EditElements {
      target,
      edit: ElementEdit::SetBound { maximum: false },
    }
    .prepare(&state)
    .unwrap()
    .unwrap();
    // Make only the second event stale, after the first event can be applied.
    state
      .execute(Command::EditSlot {
        target: SlotTarget {
          pattern_index: 0,
          row_index: 0,
          track_index: 1,
        },
        edit: SlotEdit::SetVelocity(Velocity(42)),
      })
      .unwrap();
    let snapshot = serde_json::to_value(&state.patterns).unwrap();
    assert!(state.apply_transaction(&stale).is_err());
    assert_eq!(serde_json::to_value(&state.patterns).unwrap(), snapshot);
  }

  #[test]
  fn element_effect_edit_skips_missing_effects_and_adjusts_effect_only_slots() {
    let (mut state, mut target) = element_fixture(false);
    target.column = TrackColumn::Effect;
    let transaction = state
      .execute(Command::EditElements {
        target,
        edit: ElementEdit::Adjust {
          increase: true,
          small_step: true,
        },
      })
      .unwrap()
      .unwrap();
    assert_eq!(transaction.events().count(), 1);
    assert!(matches!(
      state.patterns[0].get_slot(2, 0),
      Some(Slot::OnlyEffect(Effect::Song(SongEffect::SetTempo(value)))) if value.get() == 21
    ));
    assert!(state.patterns[0].get_note(0, 1).unwrap().effect.is_none());
    assert!(state.patterns[0].get_slot(2, 1).is_none());
  }

  #[test]
  fn element_edit_rejects_invalid_targets_and_ignores_empty_rectangles() {
    let (state, mut target) = element_fixture(false);
    target.slots.anchor = target.slots.cursor;
    assert!(
      Command::EditElements {
        target,
        edit: ElementEdit::SetBound { maximum: true },
      }
      .prepare(&state)
      .unwrap()
      .is_none()
    );
    target.slots.anchor.row_index = 3;
    assert!(
      Command::EditElements {
        target,
        edit: ElementEdit::SetBound { maximum: true },
      }
      .prepare(&state)
      .is_err()
    );
    target.slots.anchor.row_index = 0;
    target.slots.sequence_index = 1;
    assert!(
      Command::EditElements {
        target,
        edit: ElementEdit::SetBound { maximum: true },
      }
      .prepare(&state)
      .is_err()
    );
  }

  fn assert_same_document(actual: &AppState, expected: &AppState) {
    assert_eq!(actual.song_title, expected.song_title);
    assert_eq!(
      SequenceDocument::from(&actual.sequence),
      SequenceDocument::from(&expected.sequence)
    );
    assert_eq!(actual.patterns.len(), expected.patterns.len());
    assert!(
      actual
        .patterns
        .iter()
        .zip(&expected.patterns)
        .all(|(a, b)| pattern_document_eq(a, b))
    );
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
  fn structural_edits_capture_the_selected_sequence_location() {
    let mut state = test_state();
    let insertion = state
      .execute(Command::InsertPattern { sequence_index: 0 })
      .unwrap()
      .unwrap();
    assert_eq!(
      insertion.history_context(),
      Some("after sequence 1: Pattern")
    );
    let duplication = state
      .execute(Command::DuplicatePattern { sequence_index: 1 })
      .unwrap()
      .unwrap();
    assert_eq!(
      duplication.history_context(),
      Some("after sequence 2: New pattern")
    );
    let deletion = state
      .execute(Command::DeletePattern { sequence_index: 1 })
      .unwrap()
      .unwrap();
    assert_eq!(deletion.history_context(), Some("sequence 2: New pattern"));
    assert_eq!(
      deletion.inverted().history_context(),
      deletion.history_context()
    );
  }

  #[test]
  fn inverse_round_trips_each_event_kind_and_compound_pattern_edits() {
    let mut state = test_state();
    // Later commands operate on the document produced by earlier commands.
    let commands = [
      (
        Command::RenameSong {
          title: "New song".to_owned(),
        },
        "Rename song",
      ),
      (
        Command::EditSlot {
          target: target(0, 0),
          edit: SlotEdit::Clear,
        },
        "Clear slot",
      ),
      (
        Command::EditSequence {
          index: 0,
          edit: SequenceEdit::Duplicate,
        },
        "Duplicate sequence title",
      ),
      (
        Command::InsertPattern { sequence_index: 0 },
        "Insert pattern",
      ),
      (
        Command::RenamePattern {
          pattern_index: 0,
          title: "Renamed".to_owned(),
        },
        "Rename pattern",
      ),
      (
        Command::DuplicatePattern { sequence_index: 0 },
        "Duplicate pattern",
      ),
      (
        Command::EditSequence {
          index: 0,
          edit: SequenceEdit::ExtendLoop,
        },
        "Extend loop",
      ),
      (
        Command::DeletePattern { sequence_index: 1 },
        "Delete pattern",
      ),
    ];
    for (command, description) in commands {
      let before = state.clone();
      let transaction = state.execute(command).unwrap().unwrap();
      let after = state.clone();
      assert_eq!(transaction.description(), description);
      let inverse = transaction.inverted();
      assert_eq!(inverse.description(), description);
      assert_eq!(inverse.inverted(), transaction);

      state.apply_transaction(&inverse).unwrap();
      assert_same_document(&state, &before);
      assert_eq!(state.focus.row_index, before.focus.row_index);
      assert_eq!(state.sequence.focus_index, before.sequence.focus_index);

      state.apply_transaction(&transaction).unwrap();
      assert_same_document(&state, &after);
    }
  }

  #[test]
  fn inverse_reverses_dependent_events() {
    let mut state = test_state();
    let original = transaction(
      "Rename twice",
      vec![
        Event::SongTitleChanged {
          before: "Test song".to_owned(),
          after: "First".to_owned(),
        },
        Event::SongTitleChanged {
          before: "First".to_owned(),
          after: "Second".to_owned(),
        },
      ],
    );
    state.apply_transaction(&original).unwrap();
    let inverse = original.inverted();
    state.apply_transaction(&inverse).unwrap();
    assert_eq!(state.song_title(), "Test song");
    state.apply_transaction(&original).unwrap();
    assert_eq!(state.song_title(), "Second");
  }

  #[test]
  fn stale_inverse_is_atomic() {
    let mut state = test_state();
    state
      .execute(Command::RenameSong {
        title: "Second".to_owned(),
      })
      .unwrap()
      .unwrap();

    // The first inverse event is valid, but the second is stale.
    let stale = transaction(
      "Stale inverse",
      vec![
        Event::SongTitleChanged {
          before: "Test song".to_owned(),
          after: "Unrelated".to_owned(),
        },
        Event::SongTitleChanged {
          before: "First".to_owned(),
          after: "Second".to_owned(),
        },
      ],
    )
    .inverted();
    assert!(state.apply_transaction(&stale).is_err());
    assert_eq!(state.song_title(), "Second");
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
      description: "Test stale transaction",
      history_context: None,
      history_focus: None,
      history_selection: HistorySelection::default(),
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
    let effect = Effect::Song(SongEffect::SetTempo(TwoDigits::new(25).unwrap()));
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
        after: Some(Slot::OnlyEffect(Effect::Song(SongEffect::SetTempo(value)))),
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
      description: "Test stale transaction",
      history_context: None,
      history_focus: None,
      history_selection: HistorySelection::default(),
      events: NonEmpty::from_vec(vec![
        Event::SongTitleChanged {
          before: "Test song".to_owned(),
          after: "Changed".to_owned(),
        },
        Event::SlotChanged {
          target: target(0, 1),
          pattern_title: "Pattern".to_owned(),
          before: Some(Slot::OnlyEffect(Effect::Note(NoteEffect::Delay(
            TwoDigits::new(1).unwrap(),
          )))),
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
