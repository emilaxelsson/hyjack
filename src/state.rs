pub mod clipboard;
pub mod edit;
pub mod editor_settings;
pub mod instruments;
pub mod name;
pub mod pattern;
pub mod sequence;

use std::num::NonZeroU8;
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::Result;
use nonempty::NonEmpty;
use serde::{Deserialize, Serialize};

use crate::state::edit::{
  Command, ElementEdit, Event, HistoryPosition, RectangleEdit, SelectionSnapshot, SequenceEdit,
  SlotEdit, SlotTarget, Transaction, prepare_rectangle_transaction,
};
use crate::state::editor_settings::EditorSettings;
use crate::state::instruments::{InstrumentIndex, Instruments};
use crate::state::pattern::{
  Effect, Focus, Note, Pattern, PatternBounds, PatternDefaults, PatternElementTarget,
  PatternPosition, PatternSelection, TrackColumn, Velocity,
};
#[cfg(test)]
use crate::state::pattern::{Octave, Semitone, Slot, Track};
use crate::state::sequence::Sequence;
use crate::utils::{TwoDigits, nonzero_len};

pub(crate) const DELETE_LAST_SONG_PATTERN_ERROR: &str =
  "Deleting this pattern would make the song empty.";

/// An editable song and its session state.
///
/// Document fields are private and their accessors return shared references. Edits
/// are applied through commands and transactions; loading establishes a snapshot,
/// and save normalization may compact empty storage without an event.
///
/// For example, callers cannot mutate the sequence or patterns directly:
///
/// ```compile_fail
/// # use hyjack::state::AppState;
/// fn bypass_sequence(state: &mut AppState) {
///   state.sequence().loop_region = Some((0, 0));
/// }
/// ```
///
/// ```compile_fail
/// # use hyjack::state::AppState;
/// fn bypass_pattern(state: &mut AppState) {
///   state.patterns()[0].title = "Changed".to_owned();
/// }
/// ```
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppState {
  hyjack_version: String,
  song_title: String,
  initial_bpm: NonZeroU8,
  pattern_defaults: PatternDefaults,
  track_titles: NonEmpty<String>,
  patterns: NonEmpty<Pattern>,
  sequence: Sequence,
  instruments: Instruments,
  pub focus: Focus,
  #[serde(skip, default)]
  pattern_selection: Option<PatternSelection>,
  #[serde(skip, default)]
  pub editor_settings: EditorSettings,
  #[serde(skip, default)]
  instrument_digit_entry: Option<DigitEntry>,
  #[serde(skip, default)]
  velocity_digit_entry: Option<DigitEntry>,
  #[serde(skip, default)]
  effect_digit_entry: Option<DigitEntry>,
  // Sticky after an applied edit, even if later edits restore the saved contents.
  #[serde(skip, default)]
  unsaved_changes: bool,
  #[serde(skip, default)]
  history: History,
}

#[derive(Clone, Default)]
struct History {
  undo: Vec<Transaction>,
  redo: Vec<Transaction>,
  slot_edit_group: Option<SlotEditGroup>,
}

#[derive(Clone)]
struct SlotEditGroup {
  // The entry's index, or the next insertion point if there is no net change.
  index: usize,
  target: Option<PatternElementTarget>,
}

impl History {
  fn finish_grouped_slot_edit(
    &mut self,
    group: Option<SlotEditGroup>,
    target: PatternElementTarget,
  ) {
    let Some(mut group) = group else {
      return;
    };

    // A prior net-zero group has no entry, so its next edit starts at index.
    if self.undo.len() == group.index + 2 && group.target == Some(target) {
      let (previous, next) = self.undo.split_at_mut(group.index + 1);
      match previous[group.index].merge_slot_edit(&next[0]) {
        Some(no_change) => {
          self.undo.pop();
          if no_change {
            self.undo.pop();
          }
        }
        None => group.index += 1,
      }
    } else if self.undo.len() == group.index + 2 {
      group.index += 1;
    }
    group.target = Some(target);
    self.slot_edit_group = Some(group);
  }
}

#[derive(Clone, Copy)]
struct DigitEntry {
  digit: u8,
  entered_at: Instant,
}

fn enter_digit(entry: &mut Option<DigitEntry>, digit: u8, now: Instant) -> u8 {
  const DIGIT_PAIR_TIMEOUT: Duration = Duration::from_secs(1);

  let previous_digit = entry
    .filter(|previous| now.duration_since(previous.entered_at) <= DIGIT_PAIR_TIMEOUT)
    .map(|previous| previous.digit);

  *entry = Some(DigitEntry {
    digit,
    entered_at: now,
  });

  previous_digit.map_or(digit, |previous| previous * 10 + digit)
}

impl AppState {
  /// Create an empty, editable song with the supplied metadata and instruments.
  pub fn new_stub(song_title: String, initial_bpm: NonZeroU8, instruments: Instruments) -> Self {
    let pattern_defaults = PatternDefaults::default();
    let pattern_title = "Pattern 1".to_owned();

    Self {
      hyjack_version: env!("CARGO_PKG_VERSION").to_owned(),
      song_title,
      initial_bpm,
      track_titles: NonEmpty::new("Track 1".to_owned()),
      patterns: NonEmpty::new(pattern_defaults.make_pattern(pattern_title.clone())),
      pattern_defaults,
      sequence: Sequence {
        titles: NonEmpty::new(pattern_title),
        focus_index: 0,
        end_of_song: 0,
        loop_region: None,
      },
      instruments,
      focus: Focus::default(),
      pattern_selection: None,
      editor_settings: EditorSettings::default(),
      instrument_digit_entry: None,
      velocity_digit_entry: None,
      effect_digit_entry: None,
      unsaved_changes: false,
      history: History::default(),
    }
  }

  pub fn load_from_file(path: &Path) -> Result<Self> {
    let json = std::fs::read_to_string(path)?;
    let mut state: Self = serde_json::from_str(&json)?;

    // Protect against mistakes from manual edits
    state.sequence.cap_end_of_song();

    for pattern in &state.patterns {
      anyhow::ensure!(
        pattern.tracks.len() <= state.track_titles.len(),
        "Pattern '{}' has {} tracks but only {} track titles are configured",
        pattern.title,
        pattern.tracks.len(),
        state.track_titles.len()
      );
      for track in &pattern.tracks {
        anyhow::ensure!(
          track.notes.len() <= pattern.num_rows.get(),
          "Pattern '{}' has a track with {} notes but only {} rows",
          pattern.title,
          track.notes.len(),
          pattern.num_rows
        );
      }
    }
    state.hyjack_version = env!("CARGO_PKG_VERSION").to_owned();
    Ok(state)
  }

  pub fn save_to_file(&mut self, path: &Path) -> Result<()> {
    self.normalize_for_save()?;
    let json = serde_json::to_string_pretty(self)?;
    std::fs::write(path, json)?;
    self.unsaved_changes = false;
    Ok(())
  }

  pub fn has_unsaved_changes(&self) -> bool {
    self.unsaved_changes
  }

  /// Prune empty storage and apply semantic save normalization before writing.
  ///
  /// The returned transaction records velocity changes, but not storage compaction.
  /// Normalization happens before serialization and persists even if writing fails.
  pub fn normalize_for_save(&mut self) -> Result<Option<Transaction>> {
    self.end_slot_edit_group();
    self.prune_empty_tracks();
    self.prune_empty_notes();
    self.execute(Command::NormalizeVelocities)
  }

  fn prune_empty_tracks(&mut self) {
    for pattern in self.patterns.iter_mut() {
      while pattern
        .tracks
        .last()
        .is_some_and(|track| track.notes.iter().all(Option::is_none))
      {
        pattern.tracks.pop();
      }
    }
  }

  fn prune_empty_notes(&mut self) {
    for pattern in self.patterns.iter_mut() {
      for track in &mut pattern.tracks {
        while track.notes.last().is_some_and(Option::is_none) {
          track.notes.pop();
        }
      }
    }
  }

  pub fn rename_song(&mut self, new_title: String) -> Result<()> {
    self.execute(Command::RenameSong { title: new_title })?;
    Ok(())
  }

  pub fn song_title(&self) -> &str {
    &self.song_title
  }

  pub fn hyjack_version(&self) -> &str {
    &self.hyjack_version
  }

  pub fn initial_bpm(&self) -> NonZeroU8 {
    self.initial_bpm
  }

  pub fn pattern_defaults(&self) -> &PatternDefaults {
    &self.pattern_defaults
  }

  pub fn track_titles(&self) -> &NonEmpty<String> {
    &self.track_titles
  }

  pub fn patterns(&self) -> &NonEmpty<Pattern> {
    &self.patterns
  }

  pub fn sequence(&self) -> &Sequence {
    &self.sequence
  }

  pub fn instruments(&self) -> &Instruments {
    &self.instruments
  }

  /// The selection belongs to the current sequence entry and follows the pattern cursor.
  pub fn pattern_selection(&self) -> Option<PatternSelection> {
    self.pattern_selection.filter(|selection| {
      selection.sequence_index == self.sequence.focus_index
        && selection.cursor == PatternPosition::from(&self.focus)
        && *selection.rows().end() < self.current_pattern_bounds().num_rows.get()
        && *selection.tracks().end() < self.current_pattern_bounds().num_tracks.get()
    })
  }

  /// Resolve the current editing column and selection, or the cursor slot alone.
  pub fn pattern_element_target(&self) -> PatternElementTarget {
    let cursor = PatternPosition::from(&self.focus);
    PatternElementTarget {
      column: self.focus.track_column,
      slots: self.pattern_selection().unwrap_or(PatternSelection {
        anchor: cursor,
        cursor,
        sequence_index: self.sequence.focus_index,
      }),
    }
  }

  pub fn set_pattern_selection(&mut self, anchor: PatternPosition) {
    self.pattern_selection = Some(PatternSelection {
      anchor,
      cursor: PatternPosition::from(&self.focus),
      sequence_index: self.sequence.focus_index,
    });
  }

  pub fn clear_pattern_selection(&mut self) {
    self.pattern_selection = None;
  }

  // Discard a selection when another operation moves the cursor or changes its bounds.
  fn clear_stale_pattern_selection(&mut self) {
    if self.pattern_selection().is_none() {
      self.clear_pattern_selection();
    }
  }

  /// Change only the serialized session focus, without editing the sequence.
  pub fn sequence_focus_mut(&mut self) -> &mut usize {
    &mut self.sequence.focus_index
  }

  pub fn to_previous_sequence_title(&mut self) {
    self.sequence.to_previous_title();
  }

  pub fn to_next_sequence_title(&mut self) {
    self.sequence.to_next_title();
  }

  pub fn to_previous_sequence_page(&mut self, page_size: usize) {
    self.sequence.to_previous_page(page_size);
  }

  pub fn to_next_sequence_page(&mut self, page_size: usize) {
    self.sequence.to_next_page(page_size);
  }

  pub fn to_first_sequence_title(&mut self) {
    self.sequence.to_first_title();
  }

  pub fn to_last_sequence_title(&mut self) {
    self.sequence.to_last_title();
  }

  // Test fixtures can bypass the edit boundary to set up document state.

  #[cfg(test)]
  pub(crate) fn test_patterns_mut(&mut self) -> &mut NonEmpty<Pattern> {
    &mut self.patterns
  }

  #[cfg(test)]
  pub(crate) fn test_sequence_mut(&mut self) -> &mut Sequence {
    &mut self.sequence
  }

  #[cfg(test)]
  pub(crate) fn test_track_titles_mut(&mut self) -> &mut NonEmpty<String> {
    &mut self.track_titles
  }

  #[cfg(test)]
  pub(crate) fn test_pattern_defaults_mut(&mut self) -> &mut PatternDefaults {
    &mut self.pattern_defaults
  }

  #[cfg(test)]
  pub(crate) fn test_instruments_mut(&mut self) -> &mut Instruments {
    &mut self.instruments
  }

  #[cfg(test)]
  pub(crate) fn test_initial_bpm_mut(&mut self) -> &mut NonZeroU8 {
    &mut self.initial_bpm
  }

  /// Prepare and apply an edit, returning its transaction when it changed the document.
  pub fn execute(&mut self, command: Command) -> Result<Option<Transaction>> {
    if matches!(command, Command::EditInstrumentState { .. }) {
      self.end_slot_edit_group();
    }
    let mut transaction = command.prepare(self)?;
    if let Some(transaction) = &mut transaction {
      self.apply_prepared_transaction(transaction)?;
    }
    Ok(transaction)
  }

  /// Apply a prepared transaction atomically, rejecting changes based on stale state.
  pub fn apply_transaction(&mut self, transaction: &Transaction) -> Result<()> {
    let mut history_transaction = transaction.clone();
    let had_focus = history_transaction.history_position(true).is_some();
    history_transaction.reconcile_external_slot_focus(self);
    let ambiguous_focus = had_focus && history_transaction.history_position(true).is_none();
    self.apply_prepared_transaction(&mut history_transaction)?;
    if ambiguous_focus {
      self
        .history
        .undo
        .last_mut()
        .unwrap()
        .set_history_selection(None, None);
    }
    Ok(())
  }

  fn apply_prepared_transaction(&mut self, transaction: &mut Transaction) -> Result<()> {
    let before = self.selection_snapshot();
    self.apply_transaction_without_history(transaction)?;
    let mut after = self.selection_snapshot();
    if let (Some(before), Some(current)) = (&before, &after) {
      let renamed = transaction.events().any(|event| {
        matches!(
          event,
          Event::PatternChanged { before: Some(old), after: Some(new), .. }
            if old.title == before.pattern_title && new.title == current.pattern_title
        )
      });
      if before.pattern_title != current.pattern_title && !renamed {
        after = None;
      }
    }
    if after.as_ref().is_some_and(|snapshot| {
      !Self::selection_matches_position(snapshot, transaction.history_position(false))
    }) {
      after = None;
    }
    transaction.set_history_selection(before, after);
    self.end_slot_edit_group();
    self.history.undo.push(transaction.clone());
    self.history.redo.clear();
    Ok(())
  }

  /// Transactions available for undo, oldest first.
  pub fn undo_history(&self) -> &[Transaction] {
    &self.history.undo
  }

  /// Transactions available for redo, with the next redo last.
  pub fn redo_history(&self) -> &[Transaction] {
    &self.history.redo
  }

  /// Undo the latest edit, returning whether an edit was undone.
  pub fn undo(&mut self) -> Result<bool> {
    self.end_slot_edit_group();
    let Some(transaction) = self.history.undo.last() else {
      return Ok(false);
    };
    let inverse = transaction.inverted();
    self.apply_transaction_without_history(&inverse)?;
    let transaction = self.history.undo.pop().unwrap();
    self.focus_history_position(transaction.history_position(true));
    self.clamp_history_focus();
    self.restore_history_selection(&transaction, true);
    self.history.redo.push(transaction);
    self.reset_digit_entries();
    Ok(true)
  }

  /// Redo the latest undone edit, returning whether an edit was redone.
  pub fn redo(&mut self) -> Result<bool> {
    self.end_slot_edit_group();
    let Some(transaction) = self.history.redo.last().cloned() else {
      return Ok(false);
    };
    self.apply_transaction_without_history(&transaction)?;
    self.focus_history_position(transaction.history_position(false));
    self.clamp_history_focus();
    self.restore_history_selection(&transaction, false);
    self.history.undo.push(self.history.redo.pop().unwrap());
    self.reset_digit_entries();
    Ok(true)
  }

  fn clamp_history_focus(&mut self) {
    self.sequence.focus_index = self
      .sequence
      .focus_index
      .min(self.sequence.titles.len() - 1);
    self.refocus_pattern();
  }

  fn selection_snapshot(&self) -> Option<SelectionSnapshot> {
    let selection = self.pattern_selection?;
    let title = self.sequence.titles.get(selection.sequence_index)?;
    let pattern = self
      .patterns
      .iter()
      .find(|pattern| &pattern.title == title)?;
    (selection.sequence_index == self.sequence.focus_index
      && selection.cursor == PatternPosition::from(&self.focus)
      && *selection.rows().end() < pattern.num_rows.get()
      && *selection.tracks().end() < self.track_titles.len())
    .then(|| SelectionSnapshot {
      selection,
      pattern_title: title.clone(),
    })
  }

  pub(crate) fn update_latest_history_selection(&mut self) {
    let after = self.selection_snapshot();
    if let Some(transaction) = self.history.undo.last_mut() {
      let after = after.filter(|snapshot| {
        Self::selection_matches_position(snapshot, transaction.history_position(false))
      });
      transaction.set_history_selection_after(after);
    }
  }

  fn selection_matches_position(
    snapshot: &SelectionSnapshot,
    position: Option<&HistoryPosition>,
  ) -> bool {
    let selection = snapshot.selection;
    match position {
      Some(HistoryPosition::Sequence(index)) => selection.sequence_index == *index,
      Some(HistoryPosition::Slot {
        sequence_index,
        pattern_title,
        target,
      }) => {
        selection.sequence_index == *sequence_index
          && snapshot.pattern_title == *pattern_title
          && selection.cursor.row_index == target.row_index
          && selection.cursor.track_index == target.track_index
      }
      None => true,
    }
  }

  fn restore_history_selection(&mut self, transaction: &Transaction, undo: bool) {
    self.clear_pattern_selection();
    let Some(snapshot) = transaction.history_selection(undo) else {
      return;
    };
    let selection = snapshot.selection;
    if !Self::selection_matches_position(snapshot, transaction.history_position(undo))
      || self.sequence.titles.get(selection.sequence_index) != Some(&snapshot.pattern_title)
    {
      return;
    }
    let Some(pattern) = self
      .patterns
      .iter()
      .find(|pattern| pattern.title == snapshot.pattern_title)
    else {
      return;
    };
    if *selection.rows().end() >= pattern.num_rows.get()
      || *selection.tracks().end() >= self.track_titles.len()
    {
      return;
    }
    self.sequence.focus_index = selection.sequence_index;
    self.focus.row_index = selection.cursor.row_index;
    self.focus.track_index = selection.cursor.track_index;
    self.pattern_selection = Some(selection);
  }

  fn focus_history_position(&mut self, position: Option<&HistoryPosition>) {
    match position {
      Some(HistoryPosition::Sequence(index)) => {
        self.sequence.focus_index = (*index).min(self.sequence.titles.len() - 1);
      }
      Some(HistoryPosition::Slot {
        sequence_index,
        pattern_title,
        target,
      }) if self.sequence.titles.get(*sequence_index) == Some(pattern_title) => {
        self.sequence.focus_index = *sequence_index;
        self.focus.row_index = target.row_index;
        self.focus.track_index = target.track_index;
      }
      _ => {}
    }
  }

  fn reset_digit_entries(&mut self) {
    self.instrument_digit_entry = None;
    self.velocity_digit_entry = None;
    self.effect_digit_entry = None;
  }

  fn apply_transaction_without_history(&mut self, transaction: &Transaction) -> Result<()> {
    // A single event validates before mutating; only compound edits need a staged clone.
    if transaction.events().nth(1).is_none() {
      transaction.apply_to(self)?;
    } else {
      // History can be large and is not modified by event replay. Exclude it from
      // the staged clone, restoring it before replay so failures leave it intact.
      let history = std::mem::take(&mut self.history);
      let mut staged = self.clone();
      self.history = history;
      transaction.apply_to(&mut staged)?;
      staged.history = std::mem::take(&mut self.history);
      *self = staged;
    }
    self.unsaved_changes = true;
    Ok(())
  }

  // Get the index of the currently focused pattern in the `patterns` list.
  //
  // This has linear time complexity. Maybe switch to hash map if this becomes a
  // performance issue.
  pub fn get_current_pattern_index(&self) -> usize {
    let title = self
      .sequence
      .titles
      .get(self.sequence.focus_index)
      .expect("Sequence focus index is out of bounds");

    self
      .patterns
      .iter()
      .position(|p| p.title == *title)
      .unwrap_or_else(|| panic!("Pattern not found: {}", title))
  }

  pub fn get_current_pattern(&self) -> &Pattern {
    self.patterns.get(self.get_current_pattern_index()).unwrap()
  }

  fn current_pattern_bounds(&self) -> PatternBounds {
    PatternBounds {
      num_rows: self.get_current_pattern().num_rows,
      num_tracks: nonzero_len(&self.track_titles),
    }
  }

  /// Ensure that the pattern focus is within the bounds of the current pattern.
  pub fn refocus_pattern(&mut self) {
    self.focus.refocus(&self.current_pattern_bounds());
    self.clear_stale_pattern_selection();
  }

  /// Navigate to the previous pattern row, crossing to the preceding sequence title at row zero.
  pub fn to_previous_pattern_row(&mut self) {
    if self.focus.row_index > 0 {
      self.focus.to_previous_row();
      return;
    }

    let previous_sequence_index = self.sequence.focus_index.saturating_sub(1);
    if previous_sequence_index == self.sequence.focus_index {
      return;
    }

    self.sequence.focus_index = previous_sequence_index;
    let bounds = self.current_pattern_bounds();
    self.focus.row_index = bounds.num_rows.get() - 1;
    self.focus.refocus(&bounds);
  }

  /// Navigate to the next pattern row, crossing to the following sequence title at the last row.
  pub fn to_next_pattern_row(&mut self) {
    let bounds = self.current_pattern_bounds();
    if self.focus.row_index + 1 < bounds.num_rows.get() {
      self.focus.to_next_row(bounds);
      return;
    }

    if self.sequence.focus_index + 1 >= self.sequence.titles.len() {
      return;
    }

    self.sequence.focus_index += 1;
    self.focus.row_index = 0;
    self.refocus_pattern();
  }

  /// Navigate to the previous pattern in the sequence.
  pub fn to_previous_pattern(&mut self) {
    let previous_sequence_index = self.sequence.focus_index.saturating_sub(1);
    if previous_sequence_index == self.sequence.focus_index {
      return;
    }

    self.sequence.focus_index = previous_sequence_index;
    self.refocus_pattern();
  }

  /// Navigate to the next pattern in the sequence.
  pub fn to_next_pattern(&mut self) {
    if self.sequence.focus_index + 1 >= self.sequence.titles.len() {
      return;
    }

    self.sequence.focus_index += 1;
    self.refocus_pattern();
  }

  /// Navigate to the first pattern column in the current row.
  pub fn to_first_pattern_column(&mut self) {
    self.focus.track_index = 0;
    self.focus.track_column = TrackColumn::Note;
  }

  /// Navigate to the last pattern column in the current row.
  pub fn to_last_pattern_column(&mut self) {
    self.focus.track_index = self.current_pattern_bounds().num_tracks.get() - 1;
    self.focus.track_column = TrackColumn::Effect;
  }

  /// Navigate to the previous track while retaining the focused column.
  pub fn to_previous_pattern_track(&mut self) {
    self.focus.to_previous_track();
  }

  /// Navigate to the next track while retaining the focused column.
  pub fn to_next_pattern_track(&mut self) {
    self.focus.to_next_track(self.current_pattern_bounds());
  }

  /// Navigate to the previous editable field in the current pattern row.
  pub fn to_previous_pattern_field(&mut self) {
    self.focus.to_previous_track_field();
  }

  /// Navigate to the next editable field in the current pattern row.
  pub fn to_next_pattern_field(&mut self) {
    self
      .focus
      .to_next_track_field(self.current_pattern_bounds());
  }

  /// Navigate to the first row of the current pattern.
  pub fn to_first_pattern_row(&mut self) {
    self.focus.row_index = 0;
  }

  /// Navigate to the last row of the current pattern.
  pub fn to_last_pattern_row(&mut self) {
    self.focus.row_index = self.current_pattern_bounds().num_rows.get() - 1;
  }

  /// Navigate to the first row of the song.
  pub fn to_first_song_row(&mut self) {
    self.sequence.focus_index = 0;
    self.focus.row_index = 0;
    self.refocus_pattern();
  }

  /// Navigate to the final song row, or to the end of the pool when already there.
  pub fn to_last_song_or_pool_row(&mut self) {
    self.sequence.focus_index = if self.sequence.focus_index >= self.sequence.end_of_song {
      self.sequence.titles.len() - 1
    } else {
      self.sequence.end_of_song
    };
    self.focus.row_index = self.current_pattern_bounds().num_rows.get() - 1;
    self.refocus_pattern();
  }

  /// Navigate to the first row, or the previous pattern when already on the first row.
  pub fn page_up_pattern(&mut self) {
    if self.focus.row_index == 0 {
      self.to_previous_pattern();
    } else {
      self.to_first_pattern_row();
    }
  }

  /// Navigate to the last row, or the next pattern when already on the last row.
  pub fn page_down_pattern(&mut self) {
    if self.focus.row_index + 1 == self.current_pattern_bounds().num_rows.get() {
      self.to_next_pattern();
    } else {
      self.to_last_pattern_row();
    }
  }

  pub fn rename_focused_pattern(&mut self, new_title: String) -> Result<()> {
    let command = Command::RenamePattern {
      pattern_index: self.get_current_pattern_index(),
      title: new_title,
    };
    if let Some(mut transaction) = command.prepare(self)? {
      transaction.set_sequence_history_focus(self.sequence.focus_index);
      self.apply_prepared_transaction(&mut transaction)?;
    }
    Ok(())
  }

  /// Apply a sequence edit and update editor focus separately from document events.
  pub fn edit_focused_sequence(&mut self, edit: SequenceEdit) -> Result<Option<Transaction>> {
    let index = self.sequence.focus_index;
    // Focus can move even when identical titles make the document edit a no-op.
    let focus_index = edit::edit_sequence(&self.sequence, index, edit)?.focus_index;
    let transaction = self.execute(Command::EditSequence { index, edit })?;
    self.sequence.focus_index = focus_index;
    Ok(transaction)
  }

  /// Duplicate the focused pattern and insert its title below the current sequence title.
  pub fn duplicate_focused_pattern(&mut self) {
    self
      .execute(Command::DuplicatePattern {
        sequence_index: self.sequence.focus_index,
      })
      .expect("focused pattern must exist");
    self.sequence.focus_index += 1;
  }

  pub fn can_delete_focused_pattern(&self) -> bool {
    let title = &self.sequence.titles[self.sequence.focus_index];
    self
      .sequence
      .titles
      .iter()
      .take(self.sequence.end_of_song + 1)
      .any(|song_title| song_title != title)
  }

  /// Delete the focused pattern and all references, while keeping the song nonempty.
  pub fn delete_focused_pattern(&mut self) -> Result<()> {
    let title = &self.sequence.titles[self.sequence.focus_index];
    let preceding_titles = self
      .sequence
      .titles
      .iter()
      .take(self.sequence.focus_index)
      .filter(|existing| *existing != title)
      .count();
    self.execute(Command::DeletePattern {
      sequence_index: self.sequence.focus_index,
    })?;
    self.sequence.focus_index = preceding_titles.min(self.sequence.titles.len() - 1);
    self.refocus_pattern();
    Ok(())
  }

  /// Create a new pattern from the song defaults and insert it below the focused sequence title.
  pub fn insert_new_pattern(&mut self) {
    self
      .execute(Command::InsertPattern {
        sequence_index: self.sequence.focus_index,
      })
      .expect("sequence focus must be valid");
    self.sequence.focus_index += 1;
    self.refocus_pattern();
  }

  /// Set the note at the current pattern focus, preserving an existing effect.
  pub fn set_focused_note(&mut self, note: Note) {
    self.edit_focused_slot(SlotEdit::SetNote(note));
  }

  /// Copy the focused note's octave, velocity, and instrument to the editor settings.
  pub fn copy_focused_note_attributes_to_editor_settings(&mut self) {
    let Some(note) = self
      .get_current_pattern()
      .get_note(self.focus.row_index, self.focus.track_index)
    else {
      return;
    };

    self.editor_settings.octave = note.octave;
    self.editor_settings.velocity = note.velocity;
    self.editor_settings.instrument = note.instrument;
  }

  /// Remove the focused note and its note effect, preserving a song effect.
  pub fn remove_focused_note(&mut self) {
    self.edit_focused_slot(SlotEdit::RemoveNote);
  }

  /// Remove selected notes and note effects as one edit, preserving song effects.
  pub fn remove_selected_notes(&mut self) -> Result<Option<Transaction>> {
    self.edit_selected_slots(RectangleEdit::RemoveNotes)
  }

  /// Clear selected slots as one edit.
  pub fn clear_selected_slots(&mut self) -> Result<Option<Transaction>> {
    self.edit_selected_slots(RectangleEdit::Clear)
  }

  fn edit_selected_slots(&mut self, edit: RectangleEdit) -> Result<Option<Transaction>> {
    let Some(selection) = self.pattern_selection() else {
      return Ok(None);
    };
    let slots = clipboard::ClipboardSlots::from_state(self)?;
    let target = SlotTarget {
      pattern_index: self.get_current_pattern_index(),
      row_index: *selection.rows().start(),
      track_index: *selection.tracks().start(),
    };
    let mut transaction = prepare_rectangle_transaction(self, target, slots, edit)?;
    if let Some(transaction) = &mut transaction {
      self.apply_prepared_transaction(transaction)?;
    }
    Ok(transaction)
  }

  /// Remove the entire slot at the current pattern focus.
  pub fn clear_focused_slot(&mut self) {
    self.edit_focused_slot(SlotEdit::Clear);
  }

  /// Adjust the value in the focused pattern column.
  pub fn adjust_focused_note(&mut self, increase: bool, small_step: bool) {
    let target = self.pattern_element_target();
    self.edit_slot_at(
      target.slots.cursor,
      SlotEdit::Adjust {
        column: target.column,
        increase,
        small_step,
      },
    );
  }

  /// Set the value in the focused pattern column to its minimum or maximum.
  pub fn set_focused_note_to_bound(&mut self, maximum: bool) {
    let target = self.pattern_element_target();
    self.edit_slot_at(
      target.slots.cursor,
      SlotEdit::SetBound {
        column: target.column,
        maximum,
      },
    );
  }

  pub(crate) fn edit_pattern_elements(&mut self, edit: ElementEdit) -> Result<()> {
    let target = self.pattern_element_target();
    if let Some(mut transaction) = (Command::EditElements { target, edit }).prepare(self)? {
      self.apply_grouped_slot_edit(&mut transaction, target)?;
    }
    Ok(())
  }

  pub(crate) fn begin_slot_edit_group(&mut self) {
    if self.history.slot_edit_group.is_none() {
      self.history.slot_edit_group = Some(SlotEditGroup {
        index: self.history.undo.len(),
        target: None,
      });
    }
  }

  pub(crate) fn end_slot_edit_group(&mut self) {
    self.history.slot_edit_group = None;
  }

  /// Set the instrument of the focused note from a digit typed in the pattern editor.
  pub fn set_focused_note_instrument_digit(&mut self, digit: u8, now: Instant) {
    let instrument = enter_digit(&mut self.instrument_digit_entry, digit, now);

    self.edit_focused_slot(SlotEdit::SetInstrument(InstrumentIndex(instrument)));
  }

  /// Set the velocity of the focused note from a digit typed in the pattern editor.
  pub fn set_focused_note_velocity_digit(&mut self, digit: u8, now: Instant) {
    let velocity = enter_digit(&mut self.velocity_digit_entry, digit, now);

    self.edit_focused_slot(SlotEdit::SetVelocity(Velocity(velocity)));
  }

  /// Replace the focused slot's effect and start a fresh effect digit entry.
  pub fn set_focused_note_effect(&mut self, effect: Option<Effect>) {
    self.effect_digit_entry = None;
    self.edit_focused_slot(SlotEdit::SetEffect(effect));
  }

  /// Set the focused effect value from a digit typed in the pattern editor.
  pub fn set_focused_note_effect_digit(&mut self, digit: u8, now: Instant) {
    assert!(digit <= 9, "effect digit must be between 0 and 9");
    if self
      .get_current_pattern()
      .get_slot(self.focus.row_index, self.focus.track_index)
      .and_then(|slot| slot.effect())
      .is_none()
    {
      return;
    }

    let value = enter_digit(&mut self.effect_digit_entry, digit, now);
    self.edit_focused_slot(SlotEdit::SetEffectValue(TwoDigits::new(value).unwrap()));
  }

  fn edit_focused_slot(&mut self, edit: SlotEdit) {
    self.edit_slot_at(PatternPosition::from(&self.focus), edit);
  }

  fn edit_slot_at(&mut self, position: PatternPosition, edit: SlotEdit) {
    let target = SlotTarget {
      pattern_index: self.get_current_pattern_index(),
      row_index: position.row_index,
      track_index: position.track_index,
    };
    if target.row_index >= self.patterns[target.pattern_index].num_rows.get()
      || target.track_index >= self.track_titles.len()
    {
      return;
    }
    if let Some(mut transaction) = (Command::EditSlot { target, edit })
      .prepare(self)
      .expect("a focused slot edit must prepare from the current state")
    {
      transaction.set_slot_history_focus(self.sequence.focus_index);
      let target = PatternElementTarget {
        column: self.focus.track_column,
        slots: PatternSelection {
          anchor: position,
          cursor: position,
          sequence_index: self.sequence.focus_index,
        },
      };
      self
        .apply_grouped_slot_edit(&mut transaction, target)
        .expect("a focused slot edit must apply to the state it was prepared from");
    }
  }

  fn apply_grouped_slot_edit(
    &mut self,
    transaction: &mut Transaction,
    target: PatternElementTarget,
  ) -> Result<()> {
    let group = self.history.slot_edit_group.take();
    if let Err(error) = self.apply_prepared_transaction(transaction) {
      self.history.slot_edit_group = group;
      return Err(error);
    }
    self.history.finish_grouped_slot_edit(group, target);
    Ok(())
  }

  pub fn step_rows(&mut self) {
    let step = self.editor_settings.step;
    self.focus.jump_rows(step, self.current_pattern_bounds());
    self.clear_stale_pattern_selection();
  }
}

#[cfg(test)]
pub fn test_state() -> AppState {
  use std::num::NonZero;

  AppState {
    hyjack_version: "test".to_owned(),
    song_title: "Test song".to_owned(),
    initial_bpm: NonZeroU8::new(120).unwrap(),
    pattern_defaults: PatternDefaults::default(),
    track_titles: NonEmpty::new("Track 1".to_owned()),
    patterns: NonEmpty::new(Pattern {
      title: "Pattern".to_owned(),
      tracks: vec![Track {
        notes: vec![Some(Slot::Note(Note {
          octave: Octave(3),
          semitone: Semitone(0),
          instrument: InstrumentIndex(0),
          velocity: Velocity(50),
          effect: None,
        }))],
      }],
      num_rows: NonZero::new(1).unwrap(),
      rows_per_beat: NonZeroU8::new(4).unwrap(),
    }),
    sequence: Sequence {
      titles: NonEmpty::new("Pattern".to_owned()),
      focus_index: 0,
      end_of_song: 0,
      loop_region: None,
    },
    instruments: Instruments::DirectMapped(vec![]),
    focus: Focus {
      row_index: 0,
      track_index: 0,
      track_column: TrackColumn::Instrument,
    },
    pattern_selection: None,
    editor_settings: EditorSettings::default(),
    instrument_digit_entry: None,
    velocity_digit_entry: None,
    effect_digit_entry: None,
    unsaved_changes: false,
    history: History::default(),
  }
}

#[cfg(test)]
pub fn minimal_song() -> AppState {
  use std::num::NonZero;

  let mut state = test_state();

  state.track_titles = NonEmpty::new("Track".to_owned());
  state.patterns = NonEmpty::new(Pattern {
    title: "Pattern".to_owned(),
    tracks: vec![],
    num_rows: NonZero::new(1).unwrap(),
    rows_per_beat: NonZeroU8::new(4).unwrap(),
  });
  state.sequence = Sequence {
    titles: NonEmpty::new("Pattern".to_owned()),
    focus_index: 0,
    end_of_song: 0,
    loop_region: None,
  };

  state
}

#[cfg(test)]
mod tests {
  use std::num::{NonZero, NonZeroU8};
  use std::path::PathBuf;

  use super::*;
  use crate::state::edit::Event;
  use crate::state::instruments::{InstrumentIndex, InstrumentMetadata, InstrumentName};
  use crate::state::pattern::{Effect, NoteEffect, Octave, Semitone, SongEffect, Track};

  fn temporary_song_path(name: &str) -> PathBuf {
    let timestamp = std::time::SystemTime::now()
      .duration_since(std::time::UNIX_EPOCH)
      .unwrap()
      .as_nanos();
    std::env::temp_dir().join(format!(
      "hyjack-{name}-{}-{timestamp}.json",
      std::process::id()
    ))
  }

  fn save_and_reload(state: &mut AppState, name: &str) -> AppState {
    let path = temporary_song_path(name);
    state.save_to_file(&path).unwrap();
    let loaded = AppState::load_from_file(&path).unwrap();
    std::fs::remove_file(path).unwrap();
    loaded
  }

  #[test]
  fn song_objects_reject_unknown_fields() {
    let song: serde_json::Value = serde_json::from_str(include_str!("../tests/test.json")).unwrap();
    for path in [
      "",
      "/pattern_defaults",
      "/patterns/0",
      "/patterns/0/tracks/0",
      "/patterns/0/tracks/0/notes/0",
      "/sequence",
      "/focus",
    ] {
      let mut invalid = song.clone();
      invalid
        .pointer_mut(path)
        .unwrap()
        .as_object_mut()
        .unwrap()
        .insert("unexpected".to_owned(), serde_json::json!(true));
      assert!(
        serde_json::from_value::<AppState>(invalid.clone()).is_err(),
        "accepted unexpected field at {path}"
      );
      let file = tempfile::NamedTempFile::new().unwrap();
      std::fs::write(file.path(), invalid.to_string()).unwrap();
      assert!(
        AppState::load_from_file(file.path()).is_err(),
        "loaded unexpected field at {path}"
      );
    }

    let mut invalid = song;
    invalid["history"] = serde_json::json!({});
    assert!(serde_json::from_value::<AppState>(invalid).is_err());
  }

  #[test]
  fn song_optional_fields_remain_optional() {
    let mut song: serde_json::Value =
      serde_json::from_str(include_str!("../tests/test.json")).unwrap();
    song["sequence"]
      .as_object_mut()
      .unwrap()
      .remove("loop_region");
    song["patterns"][0]["tracks"][0]["notes"][0]
      .as_object_mut()
      .unwrap()
      .remove("effect");
    let state: AppState = serde_json::from_value(song).unwrap();
    let serialized = serde_json::to_value(state).unwrap();
    assert!(serialized["sequence"]["loop_region"].is_null());
    assert!(serialized["patterns"][0]["tracks"][0]["notes"][0]["effect"].is_null());
  }

  #[test]
  fn element_target_resolves_selection_or_cursor_without_persisting_it() {
    let mut state = test_state();
    state.patterns[0].num_rows = NonZero::new(4).unwrap();
    state.track_titles.push("Track 2".to_owned());
    state.focus.row_index = 1;
    state.focus.track_index = 0;
    state.focus.track_column = TrackColumn::Effect;
    let cursor = PatternPosition::from(&state.focus);

    let single = state.pattern_element_target();
    assert_eq!(single.column, TrackColumn::Effect);
    assert_eq!(single.slots.anchor, cursor);
    assert_eq!(single.slots.cursor, cursor);
    assert_eq!(single.slots.sequence_index, state.sequence.focus_index);

    let anchor = PatternPosition {
      row_index: 3,
      track_index: 1,
    };
    state.set_pattern_selection(anchor);
    let target = state.pattern_element_target();
    assert_eq!(target.column, TrackColumn::Effect);
    assert_eq!(target.slots.anchor, anchor);
    assert_eq!(target.slots.cursor, cursor);
    assert_eq!(target.slots.rows(), 1..=3);
    assert_eq!(target.slots.tracks(), 0..=1);

    let loaded: AppState = serde_json::from_value(serde_json::to_value(&state).unwrap()).unwrap();
    assert_eq!(loaded.pattern_element_target(), single);
    assert!(!state.has_unsaved_changes());

    state.focus.row_index = 2;
    let stale = state.pattern_element_target();
    assert_eq!(stale.slots.anchor, PatternPosition::from(&state.focus));
    assert_eq!(stale.slots.anchor, stale.slots.cursor);
  }

  #[test]
  fn history_restores_selection_for_edits_without_a_focus_target() {
    let mut state = test_state();
    state.patterns[0].num_rows = NonZero::new(4).unwrap();
    state.focus.row_index = 2;
    state.set_pattern_selection(PatternPosition {
      row_index: 0,
      track_index: 0,
    });
    let selection = state.pattern_selection();
    let transaction = state
      .execute(Command::RenameSong {
        title: "Edited".to_owned(),
      })
      .unwrap()
      .unwrap();
    assert_eq!(transaction.inverted().inverted(), transaction);

    state.focus.row_index = 3;
    assert!(state.undo().unwrap());
    assert_eq!(state.pattern_selection(), selection);
    assert!(!transaction.history_focus_unavailable(&state, true));
    state.clear_pattern_selection();
    state.focus.row_index = 1;
    assert!(state.redo().unwrap());
    assert_eq!(state.pattern_selection(), selection);
  }

  #[test]
  fn structural_history_restores_only_the_selection_matching_each_side() {
    let mut state = test_state();
    state.patterns[0].num_rows = NonZero::new(4).unwrap();
    state.focus.row_index = 2;
    state.set_pattern_selection(PatternPosition {
      row_index: 0,
      track_index: 0,
    });
    let selection = state.pattern_selection();
    state.insert_new_pattern();
    assert!(state.pattern_selection().is_none());
    assert!(state.undo().unwrap());
    assert_eq!(state.pattern_selection(), selection);
    assert!(state.redo().unwrap());
    assert!(state.pattern_selection().is_none());
  }

  #[test]
  fn history_does_not_restore_out_of_bounds_or_wrong_pattern_selection() {
    let mut state = test_state();
    state.patterns[0].num_rows = NonZero::new(4).unwrap();
    state.focus.row_index = 1;
    state.set_pattern_selection(PatternPosition {
      row_index: 3,
      track_index: 0,
    });
    state.rename_song("Edited".to_owned()).unwrap();

    state.patterns[0].num_rows = NonZero::new(2).unwrap();
    assert!(state.undo().unwrap());
    assert!(state.pattern_selection().is_none());
    state.patterns[0].num_rows = NonZero::new(4).unwrap();
    state.patterns[0].title = "Other".to_owned();
    state.sequence.titles[0] = "Other".to_owned();
    assert!(state.redo().unwrap());
    assert!(state.pattern_selection().is_none());
  }

  #[test]
  fn external_transaction_records_destination_selection() {
    let mut source = test_state();
    source.patterns[0].num_rows = NonZero::new(4).unwrap();
    source.set_pattern_selection(PatternPosition {
      row_index: 3,
      track_index: 0,
    });
    let transaction = source
      .execute(Command::RenameSong {
        title: "Edited".to_owned(),
      })
      .unwrap()
      .unwrap();

    let mut destination = test_state();
    destination.patterns[0].num_rows = NonZero::new(4).unwrap();
    destination.focus.row_index = 2;
    destination.set_pattern_selection(PatternPosition {
      row_index: 1,
      track_index: 0,
    });
    let selection = destination.pattern_selection();
    destination.apply_transaction(&transaction).unwrap();
    destination.focus.row_index = 3;
    assert!(destination.undo().unwrap());
    assert_eq!(destination.pattern_selection(), selection);
    destination.clear_pattern_selection();
    assert!(destination.redo().unwrap());
    assert_eq!(destination.pattern_selection(), selection);
  }

  #[test]
  fn history_round_trips_document_transactions_in_order() {
    fn document_snapshot(state: &AppState) -> serde_json::Value {
      let mut snapshot = serde_json::to_value(state).unwrap();
      snapshot.as_object_mut().unwrap().remove("focus");
      snapshot["sequence"]
        .as_object_mut()
        .unwrap()
        .remove("focus_index");
      snapshot
    }

    let mut state = test_state();
    let mut snapshots = vec![document_snapshot(&state)];
    let commands = [
      Command::RenameSong {
        title: "Edited".to_owned(),
      },
      Command::EditSlot {
        target: SlotTarget {
          pattern_index: 0,
          row_index: 0,
          track_index: 0,
        },
        edit: SlotEdit::Clear,
      },
      Command::EditSequence {
        index: 0,
        edit: SequenceEdit::Duplicate,
      },
      Command::InsertPattern { sequence_index: 0 },
      Command::RenamePattern {
        pattern_index: 0,
        title: "Renamed".to_owned(),
      },
    ];
    for command in commands {
      state.execute(command).unwrap().unwrap();
      snapshots.push(document_snapshot(&state));
    }

    let edit_count = snapshots.len() - 1;
    assert_eq!(state.undo_history().len(), edit_count);
    for snapshot in snapshots.iter().rev().skip(1) {
      assert!(state.undo().unwrap());
      assert_eq!(&document_snapshot(&state), snapshot);
    }
    assert!(!state.undo().unwrap());
    assert_eq!(state.redo_history().len(), edit_count);
    assert_eq!(
      state.redo_history().last().unwrap().description(),
      "Rename song"
    );
    for snapshot in snapshots.iter().skip(1) {
      assert!(state.redo().unwrap());
      assert_eq!(&document_snapshot(&state), snapshot);
    }
    assert!(!state.redo().unwrap());
    assert_eq!(state.undo_history().len(), edit_count);
    assert!(state.redo_history().is_empty());
  }

  #[test]
  fn history_restores_the_original_occurrence_and_slot() {
    fn focus_slot(state: &mut AppState, sequence: usize, row: usize, track: usize) {
      state.sequence.focus_index = sequence;
      state.focus.row_index = row;
      state.focus.track_index = track;
    }

    fn assert_focused_slot(state: &AppState, expected: (usize, usize, usize)) {
      assert_eq!(
        (
          state.sequence.focus_index,
          state.focus.row_index,
          state.focus.track_index
        ),
        expected
      );
    }

    let mut state = test_state();
    state.patterns[0].num_rows = std::num::NonZero::new(4).unwrap();
    state.track_titles.push("Second track".to_owned());
    state.sequence.titles.push("Pattern".to_owned());
    state.sequence.end_of_song = 1;
    focus_slot(&mut state, 1, 3, 1);
    state.set_focused_note_effect(Some(Effect::Note(NoteEffect::Delay(
      TwoDigits::new(12).unwrap(),
    ))));
    focus_slot(&mut state, 0, 0, 0);
    assert!(state.undo().unwrap());
    assert_focused_slot(&state, (1, 3, 1));
    focus_slot(&mut state, 0, 0, 0);
    assert!(state.redo().unwrap());
    assert_focused_slot(&state, (1, 3, 1));
  }

  #[test]
  fn externally_targeted_slot_with_repeated_pattern_does_not_move_focus() {
    let mut state = test_state();
    state.patterns[0].num_rows = std::num::NonZero::new(3).unwrap();
    state.sequence.titles.push("Pattern".to_owned());
    state.sequence.end_of_song = 1;
    state
      .execute(Command::EditSlot {
        target: SlotTarget {
          pattern_index: 0,
          row_index: 2,
          track_index: 0,
        },
        edit: SlotEdit::SetEffect(Some(Effect::Note(NoteEffect::Delay(
          TwoDigits::new(12).unwrap(),
        )))),
      })
      .unwrap()
      .unwrap();
    state.sequence.focus_index = 1;
    state.focus.row_index = 1;
    assert!(state.undo().unwrap());
    assert_eq!((state.sequence.focus_index, state.focus.row_index), (1, 1));
    assert!(state.redo().unwrap());
    assert_eq!((state.sequence.focus_index, state.focus.row_index), (1, 1));
  }

  #[test]
  fn externally_replayed_slot_does_not_assume_the_original_occurrence() {
    let mut source = test_state();
    source.patterns[0].num_rows = std::num::NonZero::new(3).unwrap();
    source.sequence.titles.push("Pattern".to_owned());
    source.sequence.end_of_song = 1;
    source.sequence.focus_index = 1;
    source.focus.row_index = 2;
    source.set_focused_note_effect(Some(Effect::Note(NoteEffect::Delay(
      TwoDigits::new(12).unwrap(),
    ))));
    let transaction = source.undo_history().last().unwrap().clone();

    let mut destination = test_state();
    destination.patterns[0].num_rows = std::num::NonZero::new(3).unwrap();
    destination.sequence.titles.push("Pattern".to_owned());
    destination.sequence.end_of_song = 1;
    destination.focus.row_index = 1;
    destination.apply_transaction(&transaction).unwrap();
    destination.undo().unwrap();
    assert_eq!(
      (
        destination.sequence.focus_index,
        destination.focus.row_index
      ),
      (0, 1)
    );
    destination.redo().unwrap();
    assert_eq!(
      (
        destination.sequence.focus_index,
        destination.focus.row_index
      ),
      (0, 1)
    );
  }

  #[test]
  fn history_focus_tracks_sequence_moves_and_pattern_deletion() {
    let mut state = test_state();
    state.insert_new_pattern();
    state.edit_focused_sequence(SequenceEdit::MoveUp).unwrap();
    state.sequence.focus_index = 0;
    state.undo().unwrap();
    assert_eq!(
      (
        state.sequence.focus_index,
        state.sequence.titles[1].as_str()
      ),
      (1, "New pattern")
    );
    state.redo().unwrap();
    assert_eq!(
      (
        state.sequence.focus_index,
        state.sequence.titles[0].as_str()
      ),
      (0, "New pattern")
    );
    state.delete_focused_pattern().unwrap();
    assert_eq!(state.sequence.focus_index, 0);
    state.undo().unwrap();
    assert_eq!(
      (
        state.sequence.focus_index,
        state.sequence.titles[0].as_str()
      ),
      (0, "New pattern")
    );
    state.redo().unwrap();
    assert_eq!(
      (
        state.sequence.focus_index,
        state.sequence.titles[0].as_str()
      ),
      (0, "Pattern")
    );
  }

  #[test]
  fn history_focus_tracks_insertions_and_repeated_pattern_renames() {
    let mut state = test_state();
    state.sequence.titles.push("Pattern".to_owned());
    state.sequence.end_of_song = 1;
    state.sequence.focus_index = 1;
    state.rename_focused_pattern("Renamed".to_owned()).unwrap();
    state.sequence.focus_index = 0;
    state.undo().unwrap();
    assert_eq!(
      (
        state.sequence.focus_index,
        state.sequence.titles[1].as_str()
      ),
      (1, "Pattern")
    );
    state.redo().unwrap();
    assert_eq!(
      (
        state.sequence.focus_index,
        state.sequence.titles[1].as_str()
      ),
      (1, "Renamed")
    );
    state.insert_new_pattern();
    state.sequence.focus_index = 0;
    state.undo().unwrap();
    assert_eq!(state.sequence.focus_index, 1);
    state.redo().unwrap();
    assert_eq!(
      (
        state.sequence.focus_index,
        state.sequence.titles[2].as_str()
      ),
      (2, "New pattern")
    );
  }

  #[test]
  fn history_records_external_edits_and_branches_only_on_successful_changes() {
    let mut state = test_state();
    let external = Command::RenameSong {
      title: "External".to_owned(),
    }
    .prepare(&state)
    .unwrap()
    .unwrap();
    state.apply_transaction(&external).unwrap();
    assert_eq!(state.undo_history(), &[external.clone()]);
    assert!(state.undo().unwrap());

    state.rename_song("Test song".to_owned()).unwrap();
    assert!(state.rename_song("invalid@title".to_owned()).is_err());
    assert!(state.apply_transaction(&external.inverted()).is_err());
    assert!(state.undo_history().is_empty());
    assert_eq!(state.redo_history(), &[external]);

    state.rename_song("Branch".to_owned()).unwrap();
    assert_eq!(state.undo_history().len(), 1);
    assert!(state.redo_history().is_empty());
    assert!(!state.redo().unwrap());
  }

  #[test]
  fn failed_history_replays_leave_document_and_stacks_unchanged() {
    let mut state = sparse_layered_state();
    state.normalize_for_save().unwrap().unwrap();
    let original_undo = state.undo_history().to_vec();
    let note = state.patterns[0].get_note(0, 0).unwrap();
    // Undo reverses the event order, so the stale first note fails after the
    // second note has already been replayed on the staged state.
    state.patterns[0].tracks[0].notes[0] = note_slot(&note, 0, 99);
    let stale = serde_json::to_value(&state).unwrap();
    assert!(state.undo().is_err());
    assert_eq!(serde_json::to_value(&state).unwrap(), stale);
    assert_eq!(state.undo_history(), original_undo);
    assert!(state.redo_history().is_empty());

    // Restore the normalized velocity, then make the second redo event stale.
    state.patterns[0].tracks[0].notes[0] = note_slot(&note, 0, 60);
    assert!(state.undo().unwrap());
    let original_redo = state.redo_history().to_vec();
    state.patterns[0].tracks[0].notes[1] = note_slot(&note, 0, 99);
    let stale = serde_json::to_value(&state).unwrap();
    assert!(state.redo().is_err());
    assert_eq!(serde_json::to_value(&state).unwrap(), stale);
    assert!(state.undo_history().is_empty());
    assert_eq!(state.redo_history(), original_redo);
  }

  #[test]
  fn history_is_session_only() {
    let mut state = test_state();
    state.rename_song("Edited".to_owned()).unwrap();
    let serialized = serde_json::to_value(&state).unwrap();
    assert!(serialized.get("history").is_none());
    let loaded: AppState = serde_json::from_value(serialized).unwrap();
    assert!(loaded.undo_history().is_empty());
    assert!(loaded.redo_history().is_empty());

    assert!(state.undo().unwrap());
    let serialized = serde_json::to_value(&state).unwrap();
    assert!(serialized.get("history").is_none());
    let loaded: AppState = serde_json::from_value(serialized).unwrap();
    assert!(loaded.undo_history().is_empty());
    assert!(loaded.redo_history().is_empty());
  }

  fn enter_all_digits(state: &mut AppState, now: Instant) {
    enter_digit(&mut state.instrument_digit_entry, 1, now);
    enter_digit(&mut state.velocity_digit_entry, 2, now);
    enter_digit(&mut state.effect_digit_entry, 3, now);
  }

  fn assert_digit_entries_cleared(state: &AppState) {
    assert!(state.instrument_digit_entry.is_none());
    assert!(state.velocity_digit_entry.is_none());
    assert!(state.effect_digit_entry.is_none());
  }

  #[test]
  fn history_replays_preserve_editor_state_and_clear_digit_entries() {
    let mut state = test_state();
    state.rename_song("Edited".to_owned()).unwrap();
    state.editor_settings.step = 3;
    let now = Instant::now();
    enter_all_digits(&mut state, now);

    assert!(state.undo().unwrap());
    assert_eq!(state.focus.row_index, 0);
    assert_eq!(state.editor_settings.step, 3);
    assert_digit_entries_cleared(&state);
    assert!(state.has_unsaved_changes());

    enter_all_digits(&mut state, now);
    assert!(state.redo().unwrap());
    assert_digit_entries_cleared(&state);
    assert_eq!(state.focus.row_index, 0);
    assert_eq!(state.editor_settings.step, 3);
  }

  #[test]
  fn history_traversal_marks_a_saved_song_dirty() {
    let mut state = test_state();
    state.rename_song("Edited".to_owned()).unwrap();
    let directory = tempfile::tempdir().unwrap();
    state
      .save_to_file(&directory.path().join("song.json"))
      .unwrap();
    assert!(!state.has_unsaved_changes());
    assert!(state.undo().unwrap());
    assert!(state.has_unsaved_changes());

    state
      .save_to_file(&directory.path().join("song.json"))
      .unwrap();
    assert!(!state.has_unsaved_changes());
    assert!(state.redo().unwrap());
    assert!(state.has_unsaved_changes());
  }

  #[test]
  fn unsaved_changes_follow_transactions_and_successful_saves() {
    let mut state = test_state();
    assert!(!state.has_unsaved_changes());
    state.focus.row_index = 1;
    state.rename_song("Test song".to_owned()).unwrap();
    assert!(!state.has_unsaved_changes());
    assert!(state.rename_song("invalid@title".to_owned()).is_err());
    assert!(!state.has_unsaved_changes());

    state.rename_song("Edited".to_owned()).unwrap();
    assert!(state.has_unsaved_changes());
    let serialized = serde_json::to_string(&state).unwrap();
    let deserialized: AppState = serde_json::from_str(&serialized).unwrap();
    assert!(!deserialized.has_unsaved_changes());

    let directory = tempfile::tempdir().unwrap();
    assert!(state.save_to_file(directory.path()).is_err());
    assert!(state.has_unsaved_changes());
    let path = directory.path().join("song.json");
    state.save_to_file(&path).unwrap();
    assert!(!state.has_unsaved_changes());
    assert!(
      !AppState::load_from_file(&path)
        .unwrap()
        .has_unsaved_changes()
    );
    state.rename_song("Edited again".to_owned()).unwrap();
    assert!(state.has_unsaved_changes());
  }

  fn layered_test_state() -> AppState {
    let mut state = test_state();
    state.instruments = Instruments::DirectMapped(vec![
      InstrumentMetadata {
        name: InstrumentName("Layered".to_owned()),
        state: Default::default(),
        velocity_boundaries: vec![0.2, 0.4, 0.8],
      },
      InstrumentMetadata {
        name: InstrumentName("Continuous".to_owned()),
        state: Default::default(),
        velocity_boundaries: vec![],
      },
      InstrumentMetadata {
        name: InstrumentName("Narrow layer".to_owned()),
        state: Default::default(),
        velocity_boundaries: vec![0.001],
      },
    ]);
    state
  }

  fn note_slot(template: &Note, instrument: u8, velocity: u8) -> Option<Slot> {
    Some(Slot::Note(Note {
      instrument: InstrumentIndex(instrument),
      velocity: Velocity(velocity),
      ..template.clone()
    }))
  }

  fn sparse_layered_state() -> AppState {
    let mut state = layered_test_state();
    let note = state.patterns[0].get_note(0, 0).unwrap();
    state.patterns[0].num_rows = NonZero::new(4).unwrap();
    // Both notes need snapping; trailing empty storage is compacted without events.
    state.patterns[0].tracks[0].notes =
      vec![note_slot(&note, 0, 70), note_slot(&note, 0, 20), None];
    state.patterns[0].tracks.push(Track { notes: vec![None] });
    state.track_titles.push("Empty track".to_owned());
    state.sequence.titles.push("Pattern".to_owned());
    state.sequence.end_of_song = 1;
    state
  }

  fn single_layered_note_with_empty_storage(velocity: u8) -> AppState {
    let mut state = layered_test_state();
    let note = state.patterns[0].get_note(0, 0).unwrap();
    state.patterns[0].num_rows = NonZero::new(2).unwrap();
    state.patterns[0].tracks[0].notes = vec![note_slot(&note, 0, velocity), None];
    state.patterns[0].tracks.push(Track { notes: vec![] });
    state
  }

  fn layered_note_with_redo(velocity: u8) -> AppState {
    let mut state = single_layered_note_with_empty_storage(velocity);
    state.rename_song("Edited".to_owned()).unwrap();
    assert!(state.undo().unwrap());
    state
  }

  #[test]
  fn saving_song_keeps_notes_on_one_line_and_round_trips() {
    let path = temporary_song_path("save-compact-notes");
    let mut state = test_state();
    let mut note_with_effect = state.patterns[0].get_note(0, 0).unwrap();
    note_with_effect.effect = Some(Effect::Song(SongEffect::SetTempo(
      TwoDigits::new(99).unwrap(),
    )));
    state.patterns[0].num_rows = NonZero::new(4).unwrap();
    state.patterns[0].tracks[0].notes.extend([
      None,
      Some(Slot::Note(note_with_effect)),
      Some(Slot::OnlyEffect(Effect::Note(NoteEffect::Delay(
        TwoDigits::new(35).unwrap(),
      )))),
    ]);

    state.save_to_file(&path).unwrap();
    let json = std::fs::read_to_string(&path).unwrap();
    let loaded = AppState::load_from_file(&path).unwrap();
    std::fs::remove_file(path).unwrap();

    assert!(json.contains(
      r#""notes": [
            {"octave":3, "semitone":0, "instrument":0, "velocity":50, "effect":null},
            null,
            {"octave":3, "semitone":0, "instrument":0, "velocity":50, "effect":{"SetTempo":99}},
            {"Delay":35}
          ]"#
    ));
    assert!(json.contains("\"pattern_defaults\": {\n"));
    let expected = serde_json::json!([
      {"octave": 3, "semitone": 0, "instrument": 0, "velocity": 50, "effect": null},
      null,
      {"octave": 3, "semitone": 0, "instrument": 0, "velocity": 50, "effect": {"SetTempo": 99}},
      {"Delay": 35}
    ]);
    assert_eq!(
      serde_json::to_value(&loaded.patterns[0].tracks[0].notes).unwrap(),
      expected
    );
    assert_eq!(
      serde_json::to_value(&state).unwrap()["patterns"][0]["tracks"][0]["notes"],
      expected
    );
  }

  #[test]
  fn saving_song_keeps_pitch_mappings_on_one_line_and_round_trips() {
    let path = temporary_song_path("save-compact-mappings");
    let mut state = test_state();
    let instruments = serde_json::json!({
      "CustomMapped": [
        {
          "name": "Mapped",
          "state": "Mute",
          "velocity_boundaries": [],
          "auto_stop_note": false,
          "mappings": [
            {"input_max": 27, "target_instrument": 0, "output_start": 36},
            {"input_min": 28, "input_max": 29, "target_instrument": 1, "output_start": 36},
            {"input_min": 30, "target_instrument": 2, "output_start": 0}
          ]
        },
        {"name": "Empty", "state": "Solo", "velocity_boundaries": [], "auto_stop_note": false, "mappings": []}
      ]
    });
    state.instruments = serde_json::from_value(instruments.clone()).unwrap();

    state.save_to_file(&path).unwrap();
    let json = std::fs::read_to_string(&path).unwrap();
    let loaded = AppState::load_from_file(&path).unwrap();
    std::fs::remove_file(path).unwrap();

    assert!(json.contains(
      r#""mappings": [
          {"input_max":27, "target_instrument":0, "output_start":36},
          {"input_min":28, "input_max":29, "target_instrument":1, "output_start":36},
          {"input_min":30, "target_instrument":2, "output_start":0}
        ]"#
    ));
    assert!(json.contains(r#""mappings": []"#));
    assert_eq!(
      serde_json::to_value(&loaded.instruments).unwrap(),
      instruments
    );
  }

  #[test]
  fn saving_snaps_layered_notes_without_changing_note_offs_or_other_slots() {
    let mut state = layered_test_state();
    let note = state.patterns[0].get_note(0, 0).unwrap();
    state.patterns[0].num_rows = NonZero::new(8).unwrap();
    state.patterns[0].tracks[0].notes = vec![
      note_slot(&note, 0, 70),  // Nearest midpoint is 60.
      note_slot(&note, 0, 0),   // Note-off must remain zero.
      note_slot(&note, 1, 70),  // Continuous velocity is unchanged.
      note_slot(&note, 99, 70), // Unknown instrument is unchanged.
      note_slot(&note, 2, 1),   // The midpoint rounds to zero, but a note must stay nonzero.
      None,
      Some(Slot::OnlyEffect(Effect::Note(NoteEffect::Delay(
        TwoDigits::new(35).unwrap(),
      )))),
      note_slot(&note, 0, 20), // Equidistant midpoints resolve downward.
    ];
    let loaded = save_and_reload(&mut state, "save-layered");

    // Saving updates the editor as well as the serialized song.
    for song in [&state, &loaded] {
      let notes = &song.patterns[0].tracks[0].notes;
      for (row, expected) in [(0, 60), (1, 0), (2, 70), (3, 70), (4, 1), (7, 10)] {
        assert_eq!(
          notes[row].as_ref().unwrap().note().unwrap().velocity,
          Velocity(expected),
          "row {row}"
        );
      }
      assert!(notes[5].is_none());
      assert!(matches!(
        notes[6],
        Some(Slot::OnlyEffect(Effect::Note(NoteEffect::Delay(value)))) if value == TwoDigits::new(35).unwrap()
      ));
    }
  }

  #[test]
  fn history_normalization_keeps_current_focus() {
    let mut state = sparse_layered_state();
    let transaction = state.normalize_for_save().unwrap().unwrap();
    assert!(transaction.history_focus_unavailable(&state, true));
    assert!(
      transaction
        .inverted()
        .history_focus_unavailable(&state, false)
    );
    state.sequence.focus_index = 1;
    state.focus.row_index = 3;
    state.focus.track_index = 1;
    state.undo().unwrap();
    assert_eq!(
      (
        state.sequence.focus_index,
        state.focus.row_index,
        state.focus.track_index
      ),
      (1, 3, 1)
    );
    state.redo().unwrap();
    assert_eq!(
      (
        state.sequence.focus_index,
        state.focus.row_index,
        state.focus.track_index
      ),
      (1, 3, 1)
    );
  }

  #[test]
  fn saving_snaps_notes_in_every_pattern_and_track() {
    let mut state = layered_test_state();
    let note = state.patterns[0].get_note(0, 0).unwrap();
    state.patterns[0].tracks[0].notes = vec![note_slot(&note, 0, 70)];
    state.patterns[0].tracks.push(Track {
      notes: vec![note_slot(&note, 0, 99)],
    });
    state.track_titles.push("Track 2".to_owned());
    let mut second_pattern = state.patterns[0].clone();
    second_pattern.title = "Second pattern".to_owned();
    second_pattern.tracks[0].notes = vec![note_slot(&note, 0, 20)];
    second_pattern.tracks[1].notes = vec![note_slot(&note, 0, 1)];
    state.patterns.push(second_pattern);

    let loaded = save_and_reload(&mut state, "save-layered-patterns");

    for song in [&state, &loaded] {
      for (pattern, track, expected) in [(0, 0, 60), (0, 1, 90), (1, 0, 10), (1, 1, 10)] {
        assert_eq!(
          song.patterns[pattern].get_note(0, track).unwrap().velocity,
          Velocity(expected),
          "pattern {pattern}, track {track}"
        );
      }
    }
  }

  #[test]
  fn save_normalization_records_and_replays_only_semantic_changes() {
    let mut state = sparse_layered_state();
    let directory = tempfile::tempdir().unwrap();
    let snapshot_path = directory.path().join("snapshot.json");
    std::fs::write(&snapshot_path, serde_json::to_string(&state).unwrap()).unwrap();

    let transaction = state.normalize_for_save().unwrap().unwrap();
    assert_eq!(transaction.description(), "Normalize velocities");
    assert_eq!(transaction.history_context(), Some("2 slots"));
    assert_eq!(transaction.inverted().history_context(), Some("2 slots"));
    let events = transaction.events().collect::<Vec<_>>();
    assert_eq!(events.len(), 2);
    for (event, row, before, after) in [(events[0], 0, 70, 60), (events[1], 1, 20, 10)] {
      assert!(matches!(
        event,
        Event::SlotChanged {
          target: SlotTarget { pattern_index: 0, track_index: 0, row_index },
          before: Some(Slot::Note(previous)),
          after: Some(Slot::Note(normalized)),
          ..
        } if *row_index == row && previous.velocity == Velocity(before)
          && normalized.velocity == Velocity(after)
      ));
    }

    assert_eq!(state.patterns[0].tracks.len(), 1);
    assert_eq!(state.patterns[0].tracks[0].notes.len(), 2);
    state.apply_transaction(&transaction.inverted()).unwrap();
    for (row, velocity) in [(0, 70), (1, 20)] {
      assert_eq!(
        state.patterns[0].get_note(row, 0).unwrap().velocity,
        Velocity(velocity)
      );
    }
    state.apply_transaction(&transaction).unwrap();
    assert!(state.normalize_for_save().unwrap().is_none());
    // A later pattern event must replay even though compaction had no event.
    let rename = state
      .execute(Command::RenamePattern {
        pattern_index: 0,
        title: "Renamed".to_owned(),
      })
      .unwrap()
      .unwrap();

    let mut replay = AppState::load_from_file(&snapshot_path).unwrap();
    replay.sequence.focus_index = 1;
    replay.focus.row_index = 3;
    replay.apply_transaction(&transaction).unwrap();
    for row in 0..2 {
      assert_eq!(
        replay.patterns[0].get_slot(row, 0),
        state.patterns[0].get_slot(row, 0)
      );
    }
    assert_eq!(replay.patterns[0].tracks.len(), 2);
    assert_eq!(replay.patterns[0].tracks[0].notes.len(), 3);
    assert_eq!(replay.sequence.focus_index, 1);
    assert_eq!(replay.focus.row_index, 3);
    replay.apply_transaction(&rename).unwrap();
    assert_eq!(replay.patterns, state.patterns);
    assert_eq!(replay.sequence.titles, state.sequence.titles);
  }

  #[test]
  fn pattern_replay_rejects_semantic_changes_after_save_normalization() {
    let mut state = sparse_layered_state();
    let mut stale_pattern = state.clone();
    let transaction = state.normalize_for_save().unwrap().unwrap();
    let rename = state
      .execute(Command::RenamePattern {
        pattern_index: 0,
        title: "Renamed".to_owned(),
      })
      .unwrap()
      .unwrap();
    stale_pattern.apply_transaction(&transaction).unwrap();
    let note = stale_pattern.patterns[0].get_note(1, 0).unwrap();
    stale_pattern.patterns[0].tracks[0].notes[1] = note_slot(&note, 0, 99);
    let before = serde_json::to_value(&stale_pattern).unwrap();
    assert!(stale_pattern.apply_transaction(&rename).is_err());
    assert_eq!(serde_json::to_value(&stale_pattern).unwrap(), before);
  }

  #[test]
  fn save_normalization_replay_rejects_stale_slots_atomically() {
    let mut state = sparse_layered_state();
    let mut stale = state.clone();
    let transaction = state.normalize_for_save().unwrap().unwrap();
    let note = stale.patterns[0].get_note(1, 0).unwrap();
    // Make the second event stale to ensure the first one is rolled back.
    stale.patterns[0].tracks[0].notes[1] = note_slot(&note, 0, 99);
    let before = serde_json::to_value(&stale).unwrap();
    assert!(stale.apply_transaction(&transaction).is_err());
    assert_eq!(serde_json::to_value(&stale).unwrap(), before);
  }

  #[test]
  fn save_compaction_without_velocity_changes_produces_no_transaction() {
    let mut state = single_layered_note_with_empty_storage(60);

    assert!(state.normalize_for_save().unwrap().is_none());
    assert_eq!(state.patterns[0].tracks.len(), 1);
    assert_eq!(state.patterns[0].tracks[0].notes.len(), 1);
    assert_eq!(
      state.patterns[0].get_note(0, 0).unwrap().velocity,
      Velocity(60)
    );
  }

  #[test]
  fn failed_save_still_normalizes_editor() {
    let mut state = single_layered_note_with_empty_storage(70);
    let directory = tempfile::tempdir().unwrap();

    assert!(state.save_to_file(directory.path()).is_err());
    assert!(state.has_unsaved_changes());
    assert_eq!(state.patterns[0].tracks.len(), 1);
    assert_eq!(state.patterns[0].tracks[0].notes.len(), 1);
    assert_eq!(
      state.patterns[0].get_note(0, 0).unwrap().velocity,
      Velocity(60)
    );
  }

  #[test]
  fn save_normalization_branches_history_on_success_and_failure() {
    let directory = tempfile::tempdir().unwrap();
    for succeeds in [true, false] {
      // The layer snaps velocity 70 to 60, producing a semantic edit.
      let mut state = layered_note_with_redo(70);
      let path = if succeeds {
        directory.path().join("song.json")
      } else {
        // Saving to a directory fails after normalization has run.
        directory.path().to_owned()
      };

      assert_eq!(state.save_to_file(&path).is_ok(), succeeds);
      assert_eq!(state.has_unsaved_changes(), !succeeds);
      assert_eq!(state.undo_history().len(), 1);
      assert_eq!(
        state.undo_history()[0].description(),
        "Normalize velocities"
      );
      assert!(state.redo_history().is_empty());
      assert_eq!(state.patterns[0].tracks.len(), 1);
      assert_eq!(state.patterns[0].tracks[0].notes.len(), 1);

      assert!(state.undo().unwrap());
      assert!(state.has_unsaved_changes());
      assert_eq!(
        state.patterns[0].get_note(0, 0).unwrap().velocity,
        Velocity(70)
      );
      assert!(state.redo().unwrap());
      assert_eq!(
        state.patterns[0].get_note(0, 0).unwrap().velocity,
        Velocity(60)
      );
      if succeeds {
        let loaded = AppState::load_from_file(&path).unwrap();
        assert_eq!(
          loaded.patterns[0].get_note(0, 0).unwrap().velocity,
          Velocity(60)
        );
      }
    }
  }

  #[test]
  fn save_compaction_preserves_redo_on_success_and_failure() {
    let directory = tempfile::tempdir().unwrap();
    for succeeds in [true, false] {
      // Velocity 60 is already normalized, so only storage is compacted.
      let mut state = layered_note_with_redo(60);
      let path = if succeeds {
        directory.path().join("compact.json")
      } else {
        directory.path().to_owned()
      };

      assert_eq!(state.save_to_file(&path).is_ok(), succeeds);
      assert_eq!(state.has_unsaved_changes(), !succeeds);
      assert!(state.undo_history().is_empty());
      assert_eq!(state.redo_history().len(), 1);
      assert_eq!(state.patterns[0].tracks.len(), 1);
      assert_eq!(state.patterns[0].tracks[0].notes.len(), 1);
      assert!(state.redo().unwrap());
      assert_eq!(state.song_title(), "Edited");
      assert!(state.has_unsaved_changes());
    }
  }

  #[test]
  fn undoing_pattern_insertion_clamps_sequence_and_pattern_focus() {
    let mut state = test_state();
    state.insert_new_pattern();
    state.focus.row_index = state.get_current_pattern().num_rows.get() - 1;
    state.focus.track_index = 10;

    assert!(state.undo().unwrap());
    assert_eq!(state.sequence.focus_index, 0);
    assert_eq!(state.focus.row_index, 0);
    assert_eq!(state.focus.track_index, 0);
  }

  #[test]
  fn redoing_pattern_deletion_clamps_sequence_and_pattern_focus() {
    let mut state = test_state();
    state.insert_new_pattern();
    state.focus.row_index = state.get_current_pattern().num_rows.get() - 1;
    state.delete_focused_pattern().unwrap();
    assert!(state.undo().unwrap());
    state.sequence.focus_index = 1;
    state.focus.row_index = state.get_current_pattern().num_rows.get() - 1;
    assert!(state.redo().unwrap());
    assert_eq!(state.sequence.focus_index, 0);
    assert_eq!(state.focus.row_index, 0);
  }

  #[test]
  fn prune_empty_tracks_removes_only_trailing_empty_tracks_from_each_pattern() {
    let mut state = test_state();
    state.patterns[0].tracks.push(Track { notes: vec![None] });
    state.patterns[0].tracks.push(Track { notes: vec![] });

    state.patterns.push(Pattern {
      title: "Second pattern".to_owned(),
      tracks: vec![
        Track { notes: vec![] },
        state.patterns[0].tracks[0].clone(),
        Track { notes: vec![None] },
        Track { notes: vec![] },
      ],
      num_rows: NonZero::new(1).unwrap(),
      rows_per_beat: NonZeroU8::new(4).unwrap(),
    });
    state.patterns.push(Pattern {
      title: "Empty pattern".to_owned(),
      tracks: vec![Track { notes: vec![] }, Track { notes: vec![None] }],
      num_rows: NonZero::new(1).unwrap(),
      rows_per_beat: NonZeroU8::new(4).unwrap(),
    });

    state.prune_empty_tracks();

    assert_eq!(state.patterns[0].tracks.len(), 1);
    assert_eq!(state.patterns[1].tracks.len(), 2);
    assert!(state.patterns[1].tracks[0].notes.is_empty());
    assert!(state.patterns[1].tracks[1].notes[0].is_some());
    assert!(state.patterns[2].tracks.is_empty());
  }

  #[test]
  fn prune_empty_notes_removes_trailing_none_notes_throughout_song() {
    let mut state = test_state();
    state.patterns[0].tracks[0].notes.extend([None, None]);

    let note = state.patterns[0].tracks[0].notes[0].clone();
    state.patterns.push(Pattern {
      title: "Second pattern".to_owned(),
      tracks: vec![
        Track {
          notes: vec![note, None, None],
        },
        Track {
          notes: vec![None, None],
        },
        Track { notes: vec![] },
      ],
      num_rows: NonZero::new(3).unwrap(),
      rows_per_beat: NonZeroU8::new(4).unwrap(),
    });

    state.prune_empty_notes();

    assert_eq!(state.patterns[0].tracks[0].notes.len(), 1);
    assert!(state.patterns[0].tracks[0].notes[0].is_some());
    assert_eq!(state.patterns[1].tracks[0].notes.len(), 1);
    assert!(state.patterns[1].tracks[0].notes[0].is_some());
    assert!(state.patterns[1].tracks[1].notes.is_empty());
    assert!(state.patterns[1].tracks[2].notes.is_empty());
  }

  #[test]
  fn loading_song_updates_version() {
    let timestamp = std::time::SystemTime::now()
      .duration_since(std::time::UNIX_EPOCH)
      .unwrap()
      .as_nanos();
    let path = std::env::temp_dir().join(format!(
      "hyjack-load-version-{}-{timestamp}.json",
      std::process::id()
    ));
    let mut serialized_state = serde_json::to_value(test_state()).unwrap();
    serialized_state["hyjack_version"] = "old-version".into();
    std::fs::write(&path, serde_json::to_vec(&serialized_state).unwrap()).unwrap();

    let state = AppState::load_from_file(&path).unwrap();
    let file_state: serde_json::Value =
      serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    std::fs::remove_file(path).unwrap();

    assert_eq!(state.hyjack_version, env!("CARGO_PKG_VERSION"));
    assert_eq!(file_state["hyjack_version"], "old-version");
  }

  #[test]
  fn loading_song_rejects_more_tracks_than_track_titles_but_allows_fewer() {
    let timestamp = std::time::SystemTime::now()
      .duration_since(std::time::UNIX_EPOCH)
      .unwrap()
      .as_nanos();
    let path = std::env::temp_dir().join(format!(
      "hyjack-load-track-titles-{}-{timestamp}.json",
      std::process::id()
    ));
    let mut serialized_state = serde_json::to_value(test_state()).unwrap();
    serialized_state["track_titles"] = serde_json::json!(["Track 1", "Track 2"]);
    std::fs::write(&path, serde_json::to_vec(&serialized_state).unwrap()).unwrap();

    let state = AppState::load_from_file(&path).unwrap();
    assert_eq!(state.get_current_pattern().tracks.len(), 1);

    let first_track = serialized_state["patterns"][0]["tracks"][0].clone();
    serialized_state["patterns"][0]["tracks"]
      .as_array_mut()
      .unwrap()
      .push(first_track);
    let second_track = serialized_state["patterns"][0]["tracks"][0].clone();
    serialized_state["patterns"][0]["tracks"]
      .as_array_mut()
      .unwrap()
      .push(second_track);
    std::fs::write(&path, serde_json::to_vec(&serialized_state).unwrap()).unwrap();

    let error = AppState::load_from_file(&path).err().unwrap();
    std::fs::remove_file(path).unwrap();

    assert!(
      error
        .to_string()
        .contains("only 2 track titles are configured")
    );
  }

  #[test]
  fn loading_song_rejects_more_notes_than_pattern_rows_but_allows_fewer() {
    let timestamp = std::time::SystemTime::now()
      .duration_since(std::time::UNIX_EPOCH)
      .unwrap()
      .as_nanos();
    let path = std::env::temp_dir().join(format!(
      "hyjack-load-track-notes-{}-{timestamp}.json",
      std::process::id()
    ));
    let mut serialized_state = serde_json::to_value(test_state()).unwrap();
    serialized_state["patterns"][0]["num_rows"] = 2.into();
    std::fs::write(&path, serde_json::to_vec(&serialized_state).unwrap()).unwrap();

    let state = AppState::load_from_file(&path).unwrap();
    assert_eq!(state.get_current_pattern().num_rows.get(), 2);
    assert_eq!(state.get_current_pattern().tracks[0].notes.len(), 1);

    let note = serialized_state["patterns"][0]["tracks"][0]["notes"][0].clone();
    serialized_state["patterns"][0]["tracks"][0]["notes"]
      .as_array_mut()
      .unwrap()
      .extend([note.clone(), note]);
    std::fs::write(&path, serde_json::to_vec(&serialized_state).unwrap()).unwrap();

    let error = AppState::load_from_file(&path).err().unwrap();
    std::fs::remove_file(path).unwrap();

    assert!(error.to_string().contains("3 notes but only 2 rows"));
  }

  fn focused_instrument(state: &AppState) -> InstrumentIndex {
    state
      .get_current_pattern()
      .get_note(state.focus.row_index, state.focus.track_index)
      .unwrap()
      .instrument
  }

  fn focused_velocity(state: &AppState) -> Velocity {
    state
      .get_current_pattern()
      .get_note(state.focus.row_index, state.focus.track_index)
      .unwrap()
      .velocity
  }

  fn focused_octave(state: &AppState) -> Octave {
    state
      .get_current_pattern()
      .get_note(state.focus.row_index, state.focus.track_index)
      .unwrap()
      .octave
  }

  fn focused_semitone(state: &AppState) -> Semitone {
    state
      .get_current_pattern()
      .get_note(state.focus.row_index, state.focus.track_index)
      .unwrap()
      .semitone
  }

  #[test]
  fn duplicate_focused_pattern_inserts_a_unique_copy_below_the_current_title() {
    let mut state = test_state();
    state.sequence.titles.push("Pattern".to_owned());
    state.sequence.end_of_song = 1;
    state.sequence.focus_index = 0;
    state.patterns.push(Pattern {
      title: "Pattern copy".to_owned(),
      tracks: vec![Track { notes: vec![] }],
      num_rows: NonZero::new(1).unwrap(),
      rows_per_beat: NonZeroU8::new(4).unwrap(),
    });

    state.duplicate_focused_pattern();

    assert_eq!(
      state.sequence.titles,
      NonEmpty::from_vec(vec![
        "Pattern".to_owned(),
        "Pattern copy1".to_owned(),
        "Pattern".to_owned(),
      ])
      .unwrap()
    );
    assert_eq!(state.sequence.focus_index, 1);
    assert_eq!(state.sequence.end_of_song, 2);
    assert_eq!(state.patterns.len(), 3);
    assert_eq!(state.get_current_pattern().title, "Pattern copy1");
    assert_eq!(state.track_titles[0], "Track 1");

    state.duplicate_focused_pattern();

    assert_eq!(state.get_current_pattern().title, "Pattern copy2");
  }

  #[test]
  fn duplicate_focused_pattern_keeps_a_copy_of_the_last_song_title_out_of_the_pool() {
    let mut state = test_state();
    state.sequence.titles.push("Pattern".to_owned());
    state.sequence.titles.push("Pattern".to_owned());
    state.sequence.end_of_song = 1;
    state.sequence.focus_index = 1;

    state.duplicate_focused_pattern();

    assert_eq!(
      state.sequence.titles,
      NonEmpty::from_vec(vec![
        "Pattern".to_owned(),
        "Pattern".to_owned(),
        "Pattern copy".to_owned(),
        "Pattern".to_owned(),
      ])
      .unwrap()
    );
    assert_eq!(state.sequence.focus_index, 2);
    assert_eq!(state.sequence.end_of_song, 2);
    assert_eq!(state.sequence.pool_size(), 1);
  }

  #[test]
  fn deleting_pattern_removes_all_song_and_pool_references_and_refocuses() {
    let mut state = test_state();
    state.pattern_defaults.num_rows = NonZero::new(4).unwrap();
    state.insert_new_pattern();
    state.sequence.titles = NonEmpty::from_vec(
      [
        "Pattern",
        "New pattern",
        "Pattern",
        "New pattern",
        "Pattern",
      ]
      .into_iter()
      .map(str::to_owned)
      .collect(),
    )
    .unwrap();
    state.sequence.end_of_song = 2;
    state.sequence.focus_index = 2;
    state.focus.row_index = 3;
    state.sequence.loop_region = Some((0, 2));

    state.delete_focused_pattern().unwrap();

    assert_eq!(
      state.sequence.titles,
      NonEmpty::from_vec(vec!["New pattern".to_owned(), "New pattern".to_owned()]).unwrap()
    );
    assert_eq!(state.sequence.end_of_song, 0);
    assert_eq!(state.sequence.focus_index, 1);
    assert_eq!(state.get_current_pattern().title, "New pattern");
    assert_eq!(state.patterns.len(), 1);
    assert_eq!(state.sequence.loop_region, None);
    assert_eq!(state.focus.row_index, 3);
    assert!(state.undo().unwrap());
    assert_eq!(state.sequence.loop_region, Some((0, 2)));
    assert_eq!(state.sequence.titles.len(), 5);
    assert!(state.redo().unwrap());
    assert_eq!(state.sequence.loop_region, None);
    assert_eq!(state.sequence.titles.len(), 2);
  }

  #[test]
  fn deleting_pool_pattern_keeps_song_and_clamps_focus_and_row() {
    let mut state = test_state();
    state.pattern_defaults.num_rows = NonZero::new(4).unwrap();
    state.insert_new_pattern();
    state.sequence.end_of_song = 0;
    state.focus.row_index = 3;

    state.delete_focused_pattern().unwrap();

    assert_eq!(state.sequence.titles, NonEmpty::new("Pattern".to_owned()));
    assert_eq!(state.sequence.end_of_song, 0);
    assert_eq!(state.sequence.focus_index, 0);
    assert_eq!(state.focus.row_index, 0);
  }

  #[test]
  fn deleting_pattern_is_blocked_if_all_song_entries_reference_it() {
    let mut state = test_state();
    state.insert_new_pattern();
    state.sequence.end_of_song = 0;
    state.sequence.focus_index = 0;
    state.sequence.duplicate_focused_title();

    assert!(state.delete_focused_pattern().is_err());
    assert_eq!(state.patterns.len(), 2);
    assert_eq!(state.sequence.titles.len(), 3);
    assert_eq!(state.sequence.end_of_song, 1);
  }

  #[test]
  fn insert_new_pattern_uses_defaults_and_selects_the_new_song_entry() {
    let mut state = test_state();
    state.pattern_defaults = PatternDefaults {
      num_rows: NonZero::new(8).unwrap(),
      rows_per_beat: NonZeroU8::new(2).unwrap(),
    };
    state.track_titles = NonEmpty::from_vec(vec!["Drums".to_owned(), "Bass".to_owned()]).unwrap();

    state.insert_new_pattern();

    assert_eq!(
      state.sequence.titles,
      NonEmpty::from_vec(vec!["Pattern".to_owned(), "New pattern".to_owned()]).unwrap()
    );
    assert_eq!(state.sequence.focus_index, 1);
    assert_eq!(state.sequence.end_of_song, 1);
    assert_eq!(state.focus.row_index, 0);
    assert_eq!(state.focus.track_index, 0);
    let pattern = state.get_current_pattern();
    assert_eq!(pattern.num_rows.get(), 8);
    assert_eq!(pattern.rows_per_beat.get(), 2);
    assert!(pattern.tracks.is_empty());
    assert_eq!(state.track_titles[0], "Drums");
    assert_eq!(state.track_titles[1], "Bass");

    state.insert_new_pattern();
    assert_eq!(state.get_current_pattern().title, "New pattern 1");

    state.insert_new_pattern();
    assert_eq!(state.get_current_pattern().title, "New pattern 2");
    assert_eq!(
      state.sequence.titles,
      NonEmpty::from_vec(vec![
        "Pattern".to_owned(),
        "New pattern".to_owned(),
        "New pattern 1".to_owned(),
        "New pattern 2".to_owned(),
      ])
      .unwrap()
    );
  }

  #[test]
  fn new_patterns_use_song_defaults() {
    let mut state = test_state();
    state.pattern_defaults = PatternDefaults {
      num_rows: NonZero::new(8).unwrap(),
      rows_per_beat: NonZeroU8::new(2).unwrap(),
    };
    state.track_titles = NonEmpty::from_vec(vec!["Drums".to_owned(), "Bass".to_owned()]).unwrap();

    let pattern = state
      .pattern_defaults
      .make_pattern("New pattern".to_owned());

    assert_eq!(pattern.title, "New pattern");
    assert_eq!(pattern.num_rows.get(), 8);
    assert_eq!(pattern.rows_per_beat.get(), 2);
    assert!(pattern.tracks.is_empty());
    assert_eq!(state.track_titles[0], "Drums");
    assert_eq!(state.track_titles[1], "Bass");
  }

  #[test]
  fn inserting_note_materializes_only_required_implicit_tracks_and_rows() {
    let mut state = test_state();
    state.track_titles = NonEmpty::from_vec(vec!["Drums".to_owned(), "Bass".to_owned()]).unwrap();
    state.patterns.get_mut(0).unwrap().num_rows = NonZero::new(3).unwrap();
    state.patterns.get_mut(0).unwrap().tracks.clear();
    state.focus.track_index = 1;
    state.focus.row_index = 2;
    let note = state.editor_settings.make_note(Semitone(0));

    state.set_focused_note(note);

    let pattern = state.get_current_pattern();
    assert_eq!(pattern.tracks.len(), 2);
    assert!(pattern.tracks[0].notes.is_empty());
    assert_eq!(pattern.tracks[1].notes.len(), 3);
    assert_eq!(pattern.get_note(2, 1).unwrap().semitone, Semitone(0));
  }

  #[test]
  fn pattern_row_navigation_crosses_sequence_entries_at_pattern_boundaries() {
    let mut state = test_state();
    state.patterns.get_mut(0).unwrap().num_rows = NonZero::new(3).unwrap();
    state.patterns.push(Pattern {
      title: "Second pattern".to_owned(),
      tracks: vec![Track { notes: vec![] }],
      num_rows: NonZero::new(2).unwrap(),
      rows_per_beat: NonZeroU8::new(4).unwrap(),
    });
    state.sequence.titles.push("Second pattern".to_owned());

    state.to_next_pattern_row();
    assert_eq!(state.sequence.focus_index, 0);
    assert_eq!(state.focus.row_index, 1);

    state.focus.row_index = 2;
    state.to_next_pattern_row();
    assert_eq!(state.sequence.focus_index, 1);
    assert_eq!(state.focus.row_index, 0);

    state.to_previous_pattern_row();
    assert_eq!(state.sequence.focus_index, 0);
    assert_eq!(state.focus.row_index, 2);

    state.focus.row_index = 0;
    state.to_previous_pattern_row();
    assert_eq!(state.sequence.focus_index, 0);
    assert_eq!(state.focus.row_index, 0);

    state.focus.row_index = 1;
    state.to_next_pattern_row();
    assert_eq!(state.sequence.focus_index, 0);
    assert_eq!(state.focus.row_index, 2);

    state.to_next_pattern_row();
    assert_eq!(state.sequence.focus_index, 1);
    assert_eq!(state.focus.row_index, 0);

    state.focus.row_index = 1;
    state.to_next_pattern_row();
    assert_eq!(state.sequence.focus_index, 1);
    assert_eq!(state.focus.row_index, 1);
  }

  #[test]
  fn home_end_navigation_targets_pattern_columns_and_song_boundaries() {
    let mut state = test_state();
    state.patterns.get_mut(0).unwrap().num_rows = NonZero::new(3).unwrap();
    state.patterns.push(Pattern {
      title: "Second pattern".to_owned(),
      tracks: vec![Track { notes: vec![] }],
      num_rows: NonZero::new(2).unwrap(),
      rows_per_beat: NonZeroU8::new(4).unwrap(),
    });
    state
      .sequence
      .titles
      .extend(["Second pattern".to_owned(), "Pattern".to_owned()]);
    state.sequence.end_of_song = 1;
    state.sequence.focus_index = 1;
    state.focus.row_index = 1;
    state.focus.track_column = TrackColumn::Velocity;

    state.to_first_pattern_column();
    assert_eq!(state.sequence.focus_index, 1);
    assert_eq!(state.focus.row_index, 1);
    assert_eq!(state.focus.track_index, 0);
    assert_eq!(state.focus.track_column, TrackColumn::Note);

    state.to_last_pattern_column();
    assert_eq!(state.sequence.focus_index, 1);
    assert_eq!(state.focus.row_index, 1);
    assert_eq!(state.focus.track_index, 0);
    assert_eq!(state.focus.track_column, TrackColumn::Effect);

    state.to_first_song_row();
    assert_eq!(state.sequence.focus_index, 0);
    assert_eq!(state.focus.row_index, 0);
    assert_eq!(state.focus.track_column, TrackColumn::Effect);

    state.to_last_song_or_pool_row();
    assert_eq!(state.sequence.focus_index, 1);
    assert_eq!(state.focus.row_index, 1);
    assert_eq!(state.focus.track_column, TrackColumn::Effect);

    state.to_last_song_or_pool_row();
    assert_eq!(state.sequence.focus_index, 2);
    assert_eq!(state.focus.row_index, 2);
  }

  #[test]
  fn page_navigation_seeks_pattern_boundaries_before_changing_patterns() {
    let mut state = test_state();
    state.patterns.get_mut(0).unwrap().num_rows = NonZero::new(3).unwrap();
    state.patterns.push(Pattern {
      title: "Second pattern".to_owned(),
      tracks: vec![Track { notes: vec![] }],
      num_rows: NonZero::new(2).unwrap(),
      rows_per_beat: NonZeroU8::new(4).unwrap(),
    });
    state.sequence.titles.push("Second pattern".to_owned());
    state.focus.row_index = 2;
    state.focus.track_column = TrackColumn::Velocity;

    state.page_up_pattern();
    assert_eq!(state.sequence.focus_index, 0);
    assert_eq!(state.focus.row_index, 0);

    state.page_up_pattern();
    assert_eq!(state.sequence.focus_index, 0);
    assert_eq!(state.focus.row_index, 0);

    state.page_down_pattern();
    assert_eq!(state.sequence.focus_index, 0);
    assert_eq!(state.focus.row_index, 2);

    state.page_down_pattern();
    assert_eq!(state.sequence.focus_index, 1);
    assert_eq!(state.focus.row_index, 1);
    assert_eq!(state.focus.track_column, TrackColumn::Velocity);

    state.page_down_pattern();
    assert_eq!(state.sequence.focus_index, 1);

    state.page_up_pattern();
    assert_eq!(state.sequence.focus_index, 1);
    assert_eq!(state.focus.row_index, 0);

    state.page_up_pattern();
    assert_eq!(state.sequence.focus_index, 0);
    assert_eq!(state.focus.row_index, 0);
  }

  #[test]
  fn focused_note_adjustments_use_editor_setting_steps() {
    let mut state = test_state();
    state.instruments = Instruments::DirectMapped(
      (0..=10)
        .map(|index| InstrumentMetadata {
          name: InstrumentName(index.to_string()),
          state: Default::default(),
          velocity_boundaries: vec![],
        })
        .collect(),
    );

    state.focus.track_column = TrackColumn::Note;
    state.adjust_focused_note(true, true);
    assert_eq!(focused_semitone(&state), Semitone(1));
    state.adjust_focused_note(false, true);
    assert_eq!(focused_semitone(&state), Semitone(0));
    state.adjust_focused_note(false, true);
    assert_eq!(focused_semitone(&state), Semitone(11));
    assert_eq!(focused_octave(&state), Octave(2));
    state.adjust_focused_note(true, true);
    assert_eq!(focused_semitone(&state), Semitone(0));
    assert_eq!(focused_octave(&state), Octave(3));
    state.set_focused_note(Note {
      octave: Octave(3),
      semitone: Semitone(11),
      instrument: InstrumentIndex(0),
      velocity: Velocity(50),
      effect: None,
    });
    state.adjust_focused_note(true, true);
    assert_eq!(focused_semitone(&state), Semitone(0));
    assert_eq!(focused_octave(&state), Octave(4));
    state.adjust_focused_note(true, false);
    assert_eq!(focused_octave(&state), Octave(5));
    state.adjust_focused_note(false, false);
    assert_eq!(focused_octave(&state), Octave(4));

    state.focus.track_column = TrackColumn::Instrument;
    state.adjust_focused_note(true, false);
    assert_eq!(focused_instrument(&state), InstrumentIndex(8));
    state.adjust_focused_note(true, false);
    assert_eq!(focused_instrument(&state), InstrumentIndex(10));

    state.focus.track_column = TrackColumn::Velocity;
    state.adjust_focused_note(true, false);
    assert_eq!(focused_velocity(&state), Velocity(60));
    state.adjust_focused_note(false, true);
    assert_eq!(focused_velocity(&state), Velocity(59));
  }

  #[test]
  fn layered_velocity_adjustments_use_the_notes_instrument_and_preserve_digit_entry() {
    let mut state = test_state();
    state.instruments = Instruments::DirectMapped(vec![
      InstrumentMetadata {
        name: InstrumentName("Continuous".to_owned()),
        state: Default::default(),
        velocity_boundaries: vec![],
      },
      InstrumentMetadata {
        name: InstrumentName("Layered".to_owned()),
        state: Default::default(),
        velocity_boundaries: vec![0.2, 0.4, 0.8],
      },
    ]);
    state.focus.track_column = TrackColumn::Velocity;
    state.set_focused_note(Note {
      octave: Octave(3),
      semitone: Semitone(0),
      instrument: InstrumentIndex(1),
      velocity: Velocity(80),
      effect: None,
    });

    state.adjust_focused_note(false, true);
    assert_eq!(focused_velocity(&state), Velocity(60));
    state.adjust_focused_note(false, false);
    assert_eq!(focused_velocity(&state), Velocity(30));
    state.adjust_focused_note(true, false);
    assert_eq!(focused_velocity(&state), Velocity(60));

    let now = Instant::now();
    state.set_focused_note_velocity_digit(7, now);
    state.set_focused_note_velocity_digit(0, now);
    assert_eq!(focused_velocity(&state), Velocity(70));
    state.adjust_focused_note(true, true);
    assert_eq!(focused_velocity(&state), Velocity(90));

    state.set_focused_note_velocity_digit(5, now + Duration::from_secs(2));
    state.set_focused_note_velocity_digit(5, now + Duration::from_secs(2));
    assert_eq!(focused_velocity(&state), Velocity(55));
    state.adjust_focused_note(true, true);
    assert_eq!(focused_velocity(&state), Velocity(60));
  }

  #[test]
  fn custom_instrument_velocity_editing_uses_each_notes_boundaries() {
    let mut state = test_state();
    state.instruments = serde_json::from_value(serde_json::json!({
      "CustomMapped": [
        {
          "name": "Continuous",
          "velocity_boundaries": [],
          "auto_stop_note": false,
          "mappings": [{ "target_instrument": 0, "output_start": 0 }]
        },
        {
          "name": "Layered",
          "velocity_boundaries": [0.2, 0.4, 0.8],
          "auto_stop_note": false,
          "mappings": [{ "target_instrument": 1, "output_start": 0 }]
        }
      ]
    }))
    .unwrap();
    state.focus.track_column = TrackColumn::Velocity;
    for (instrument, expected) in [(0, 71), (1, 90)] {
      state.set_focused_note(Note {
        octave: Octave(3),
        semitone: Semitone(0),
        instrument: InstrumentIndex(instrument),
        velocity: Velocity(70),
        effect: None,
      });
      state.adjust_focused_note(true, true);
      assert_eq!(focused_velocity(&state), Velocity(expected));
    }
  }

  #[test]
  fn focused_note_bounds_match_the_focused_column() {
    let mut state = test_state();
    state.instruments = Instruments::DirectMapped(
      (0..=10)
        .map(|index| InstrumentMetadata {
          name: InstrumentName(index.to_string()),
          state: Default::default(),
          velocity_boundaries: vec![],
        })
        .collect(),
    );

    state.focus.track_column = TrackColumn::Note;
    state.set_focused_note_to_bound(false);
    assert_eq!(focused_octave(&state), Octave(0));
    assert_eq!(focused_semitone(&state), Semitone(0));
    state.set_focused_note_to_bound(true);
    assert_eq!(focused_octave(&state), Octave(Note::MAX_OCTAVE));
    assert_eq!(focused_semitone(&state), Semitone(Note::MAX_SEMITONE));

    state.focus.track_column = TrackColumn::Instrument;
    state.set_focused_note_to_bound(false);
    assert_eq!(focused_instrument(&state), InstrumentIndex(0));
    state.set_focused_note_to_bound(true);
    assert_eq!(focused_instrument(&state), InstrumentIndex(10));

    state.focus.track_column = TrackColumn::Velocity;
    state.set_focused_note_to_bound(false);
    assert_eq!(focused_velocity(&state), Velocity(0));
    state.set_focused_note_to_bound(true);
    assert_eq!(focused_velocity(&state), Velocity(Velocity::MAX));
  }

  #[test]
  fn focused_instrument_digits_pair_within_one_second() {
    let mut state = test_state();
    let start = Instant::now();

    state.set_focused_note_instrument_digit(4, start);
    assert_eq!(focused_instrument(&state), InstrumentIndex(4));

    state.set_focused_note_instrument_digit(2, start + Duration::from_millis(999));
    assert_eq!(focused_instrument(&state), InstrumentIndex(42));
  }

  #[test]
  fn focused_instrument_digits_keep_only_the_latest_two() {
    let mut state = test_state();
    let start = Instant::now();

    state.set_focused_note_instrument_digit(1, start);
    state.set_focused_note_instrument_digit(2, start + Duration::from_millis(500));
    state.set_focused_note_instrument_digit(3, start + Duration::from_millis(999));

    assert_eq!(focused_instrument(&state), InstrumentIndex(23));
  }

  #[test]
  fn focused_instrument_digit_starts_over_after_one_second() {
    let mut state = test_state();
    let start = Instant::now();

    state.set_focused_note_instrument_digit(4, start);
    state.set_focused_note_instrument_digit(2, start + Duration::from_millis(1001));

    assert_eq!(focused_instrument(&state), InstrumentIndex(2));
  }

  #[test]
  fn focused_velocity_digits_keep_only_the_latest_two() {
    let mut state = test_state();
    let start = Instant::now();

    state.set_focused_note_velocity_digit(1, start);
    assert_eq!(focused_velocity(&state), Velocity(1));

    state.set_focused_note_velocity_digit(2, start + Duration::from_millis(500));
    state.set_focused_note_velocity_digit(3, start + Duration::from_millis(999));

    assert_eq!(focused_velocity(&state), Velocity(23));
  }

  #[test]
  fn focused_velocity_digit_starts_over_after_one_second() {
    let mut state = test_state();
    let start = Instant::now();

    state.set_focused_note_velocity_digit(4, start);
    state.set_focused_note_velocity_digit(2, start + Duration::from_millis(1001));

    assert_eq!(focused_velocity(&state), Velocity(2));
  }

  #[test]
  fn effect_digits_pair_roll_over_and_time_out() {
    for constructor in [
      (|value| Effect::Song(SongEffect::SetTempo(value))) as fn(TwoDigits) -> Effect,
      |value| Effect::Note(NoteEffect::Delay(value)),
      |value| Effect::Note(NoteEffect::Advance(value)),
    ] {
      let mut state = test_state();
      let start = Instant::now();
      state.set_focused_note_effect(Some(constructor(TwoDigits::new(0).unwrap())));
      for (digit, millis, value) in [(0, 0, 0), (9, 999, 9), (9, 1000, 99), (2, 2001, 2)] {
        state.set_focused_note_effect_digit(digit, start + Duration::from_millis(millis));
        assert_eq!(
          state.get_current_pattern().get_note(0, 0).unwrap().effect,
          Some(constructor(TwoDigits::new(value).unwrap()))
        );
      }

      state.set_focused_note_effect(None);
      state.set_focused_note_effect_digit(9, start + Duration::from_millis(2002));
      state.set_focused_note_effect(Some(constructor(TwoDigits::new(0).unwrap())));
      state.set_focused_note_effect_digit(3, start + Duration::from_millis(2003));
      assert_eq!(
        state.get_current_pattern().get_note(0, 0).unwrap().effect,
        Some(constructor(TwoDigits::new(3).unwrap()))
      );
    }
  }
}
