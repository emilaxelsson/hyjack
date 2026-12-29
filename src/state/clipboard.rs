//! Validated, versioned clipboard data for rectangular pattern slots.
//!
//! Keep the system clipboard alive while its contents are needed: on X11 and
//! Wayland, dropping the last clipboard handle can relinquish ownership.

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use super::AppState;
use super::edit::{RectangleEdit, SlotTarget, Transaction, prepare_rectangle_transaction};
use super::instruments::InstrumentIndex;
use super::pattern::{Note, PatternPosition, Slot, Velocity};

const FORMAT: &str = "hyjack-pattern-slots";
const VERSION: u32 = 1;

/// A nonempty rectangle of complete slots, stored in row-major order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipboardSlots {
  rows: Vec<Vec<Option<Slot>>>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ClipboardDocument {
  format: String,
  version: u32,
  rows: Vec<Vec<Option<Slot>>>,
}

// Instrument indices refer to the source song, not necessarily the destination song.
fn validate_note(note: &Note) -> Result<()> {
  ensure!(note.octave.0 <= Note::MAX_OCTAVE, "invalid note octave");
  ensure!(
    note.semitone.0 <= Note::MAX_SEMITONE,
    "invalid note semitone"
  );
  ensure!(
    note.instrument.0 <= InstrumentIndex::MAX,
    "invalid instrument index"
  );
  ensure!(note.velocity.0 <= Velocity::MAX, "invalid note velocity");
  Ok(())
}

impl ClipboardSlots {
  fn new(rows: Vec<Vec<Option<Slot>>>) -> Result<Self> {
    let width = rows.first().map_or(0, Vec::len);
    ensure!(width > 0, "clipboard rectangle must not be empty");
    ensure!(
      rows.iter().all(|row| row.len() == width),
      "clipboard rows must have the same length"
    );
    for note in rows.iter().flatten().flatten().filter_map(Slot::note) {
      validate_note(note)?;
    }
    Ok(Self { rows })
  }

  /// Capture the selection, or the whole slot under the cursor if none is selected.
  pub fn from_state(state: &AppState) -> Result<Self> {
    let pattern = state.get_current_pattern();
    let cursor = PatternPosition::from(&state.focus);
    ensure!(
      cursor.row_index < pattern.num_rows.get() && cursor.track_index < state.track_titles().len(),
      "pattern cursor is out of bounds"
    );
    let selection = state.pattern_selection();
    let rows = selection.map_or(cursor.row_index..=cursor.row_index, |s| s.rows());
    let tracks = selection.map_or(cursor.track_index..=cursor.track_index, |s| s.tracks());
    // Pattern storage is sparse; get_slot includes unallocated tracks and rows as empty slots.
    Self::new(
      rows
        .map(|row| {
          tracks
            .clone()
            .map(|track| pattern.get_slot(row, track))
            .collect()
        })
        .collect(),
    )
  }

  pub fn rows(&self) -> &[Vec<Option<Slot>>] {
    &self.rows
  }

  fn encode(&self) -> Result<String> {
    serde_json::to_string(&ClipboardDocument {
      format: FORMAT.to_owned(),
      version: VERSION,
      rows: self.rows.clone(),
    })
    .context("failed to encode pattern clipboard data")
  }

  fn decode(text: &str) -> Result<Self> {
    let document: ClipboardDocument =
      serde_json::from_str(text).context("invalid pattern clipboard data")?;
    ensure!(document.format == FORMAT, "unrecognized clipboard format");
    ensure!(
      document.version == VERSION,
      "unsupported pattern clipboard version: {}",
      document.version
    );
    Self::new(document.rows).context("invalid pattern clipboard data")
  }
}

/// Text clipboard access, separated from the format for error handling and testing.
pub trait Clipboard {
  fn get_text(&mut self) -> Result<String>;
  fn set_text(&mut self, text: String) -> Result<()>;
}

/// A system clipboard handle that should be retained for the application session.
pub struct SystemClipboard(arboard::Clipboard);

impl SystemClipboard {
  pub fn new() -> Result<Self> {
    Ok(Self(
      arboard::Clipboard::new().context("failed to open system clipboard")?,
    ))
  }
}

impl Clipboard for SystemClipboard {
  fn get_text(&mut self) -> Result<String> {
    Ok(self.0.get_text()?)
  }

  fn set_text(&mut self, text: String) -> Result<()> {
    Ok(self.0.set_text(text)?)
  }
}

/// Copy the current selection without modifying the document.
pub fn copy(state: &AppState, clipboard: &mut (impl Clipboard + ?Sized)) -> Result<()> {
  let text = ClipboardSlots::from_state(state)?.encode()?;
  write_text(clipboard, text)
}

fn write_text(clipboard: &mut (impl Clipboard + ?Sized), text: String) -> Result<()> {
  clipboard
    .set_text(text)
    .context("failed to write system clipboard")
}

/// Read and validate all clipboard contents before any document edit is attempted.
pub fn read(clipboard: &mut (impl Clipboard + ?Sized)) -> Result<ClipboardSlots> {
  let text = clipboard
    .get_text()
    .context("failed to read system clipboard")?;
  ClipboardSlots::decode(&text)
}

/// Copy the selection (or focused slot), then clear it as one undoable edit.
pub fn cut(
  state: &mut AppState,
  clipboard: &mut (impl Clipboard + ?Sized),
) -> Result<Option<Transaction>> {
  let slots = ClipboardSlots::from_state(state)?;
  let selection = state.pattern_selection();
  let target = SlotTarget {
    pattern_index: state.get_current_pattern_index(),
    row_index: selection.map_or(state.focus.row_index, |s| *s.rows().start()),
    track_index: selection.map_or(state.focus.track_index, |s| *s.tracks().start()),
  };
  let text = slots.encode()?;
  // Prepare before writing, but only apply after clipboard ownership succeeds.
  let mut transaction = prepare_rectangle_transaction(state, target, slots, RectangleEdit::Cut)?;
  write_text(clipboard, text)?;
  if let Some(transaction) = &mut transaction {
    state.apply_prepared_transaction(transaction)?;
  }
  Ok(transaction)
}

/// Paste at the cursor, replacing slots or mixing only nonempty source slots.
pub fn paste(
  state: &mut AppState,
  clipboard: &mut (impl Clipboard + ?Sized),
  mix: bool,
) -> Result<Option<Transaction>> {
  let slots = read(clipboard)?;
  let target = SlotTarget {
    pattern_index: state.get_current_pattern_index(),
    row_index: state.focus.row_index,
    track_index: state.focus.track_index,
  };
  let mut transaction = prepare_rectangle_transaction(
    state,
    target,
    slots,
    if mix {
      RectangleEdit::Mix
    } else {
      RectangleEdit::Replace
    },
  )?;
  if let Some(transaction) = &mut transaction {
    state.apply_prepared_transaction(transaction)?;
  }
  Ok(transaction)
}

#[cfg(test)]
mod tests {
  use anyhow::bail;
  use serde_json::json;

  use super::*;
  use crate::state::edit::Command;
  use crate::state::pattern::{Effect, NoteEffect, Octave, Semitone, SongEffect};
  use crate::utils::TwoDigits;

  #[derive(Default)]
  struct TestClipboard {
    text: String,
    fail_read: bool,
    fail_write: bool,
  }

  impl TestClipboard {
    fn with_slots(rows: Vec<Vec<Option<Slot>>>) -> Self {
      Self {
        text: ClipboardSlots::new(rows).unwrap().encode().unwrap(),
        ..Default::default()
      }
    }
  }

  impl Clipboard for TestClipboard {
    fn get_text(&mut self) -> Result<String> {
      ensure!(!self.fail_read, "read failed");
      Ok(self.text.clone())
    }

    fn set_text(&mut self, text: String) -> Result<()> {
      if self.fail_write {
        bail!("write failed");
      }
      self.text = text;
      Ok(())
    }
  }

  fn assert_rejected(text: &str) {
    let mut clipboard = TestClipboard {
      text: text.to_owned(),
      ..Default::default()
    };
    assert!(read(&mut clipboard).is_err(), "accepted {text}");
  }

  #[test]
  fn copies_full_selection_including_empty_and_effect_only_slots() {
    let mut state: AppState = serde_json::from_str(include_str!("../../tests/test.json")).unwrap();
    *state.sequence_focus_mut() = 0;
    state.focus.row_index = 1;
    state.set_focused_note_effect(Some(Effect::Note(NoteEffect::Delay(
      TwoDigits::new(37).unwrap(),
    ))));
    state.focus.row_index = 0;
    state.focus.track_index = 0;
    state.set_pattern_selection(PatternPosition {
      row_index: 2,
      track_index: 1,
    });

    let mut clipboard = TestClipboard::default();
    copy(&state, &mut clipboard).unwrap();
    let slots = read(&mut clipboard).unwrap();
    assert_eq!(
      slots.rows(),
      &[
        vec![
          Some(Slot::Note(Note {
            octave: Octave(3),
            semitone: Semitone(0),
            instrument: InstrumentIndex(2),
            velocity: Velocity(75),
            effect: None,
          })),
          None,
        ],
        vec![
          Some(Slot::OnlyEffect(Effect::Note(NoteEffect::Delay(
            TwoDigits::new(37).unwrap()
          )))),
          None
        ],
        vec![None, None],
      ]
    );
  }

  #[test]
  fn copies_only_focused_slot_without_selection() {
    let mut state = crate::state::test_state();
    state.set_focused_note_effect(Some(Effect::Song(SongEffect::SetTempo(
      TwoDigits::new(12).unwrap(),
    ))));
    let mut clipboard = TestClipboard::default();
    copy(&state, &mut clipboard).unwrap();
    assert_eq!(
      read(&mut clipboard).unwrap().rows(),
      &[vec![state.get_current_pattern().get_slot(0, 0)]]
    );
  }

  #[test]
  fn reports_clipboard_access_failures() {
    let state = crate::state::test_state();
    let mut clipboard = TestClipboard {
      text: "existing".to_owned(),
      fail_read: true,
      fail_write: true,
    };
    assert!(format!("{:#}", copy(&state, &mut clipboard).unwrap_err()).contains("write failed"));
    assert_eq!(clipboard.text, "existing");
    assert!(format!("{:#}", read(&mut clipboard).unwrap_err()).contains("read failed"));
    assert!(!state.has_unsaved_changes());
  }

  #[test]
  fn rejects_invalid_clipboard_envelopes_and_rectangles() {
    let cases = [
      "not json",
      r#"{"format":"other","version":1,"rows":[[null]]}"#,
      r#"{"format":"hyjack-pattern-slots","version":2,"rows":[[null]]}"#,
      r#"{"format":"hyjack-pattern-slots","version":1,"rows":[]}"#,
      r#"{"format":"hyjack-pattern-slots","version":1,"rows":[[]]}"#,
      r#"{"format":"hyjack-pattern-slots","version":1,"rows":[[null],[]]}"#,
    ];
    for text in cases {
      assert_rejected(text);
    }
  }

  #[test]
  fn rejects_out_of_range_slot_values() {
    let valid_note = json!({"octave": 3, "semitone": 0, "instrument": 0, "velocity": 50});
    for (field, invalid_value) in [
      ("octave", 9),
      ("semitone", 12),
      ("instrument", 100),
      ("velocity", 100),
    ] {
      let mut note = valid_note.clone();
      note[field] = json!(invalid_value);
      let document = json!({"format": FORMAT, "version": VERSION, "rows": [[note]]});
      assert_rejected(&document.to_string());
    }
    let document = json!({"format": FORMAT, "version": VERSION, "rows": [[{"Delay": 100}]]});
    assert_rejected(&document.to_string());
  }

  #[test]
  fn rejects_unknown_note_fields_in_clipboard() {
    let note = json!({
      "octave": 3, "semitone": 0, "instrument": 0, "velocity": 50, "Delay": 20
    });
    let document = json!({"format": FORMAT, "version": VERSION, "rows": [[note]]});
    assert_rejected(&document.to_string());
  }

  fn song() -> AppState {
    let mut state: AppState = serde_json::from_str(include_str!("../../tests/test.json")).unwrap();
    *state.sequence_focus_mut() = 0;
    state
  }

  fn effect(value: u8) -> Option<Slot> {
    Some(Slot::OnlyEffect(Effect::Note(NoteEffect::Delay(
      TwoDigits::new(value).unwrap(),
    ))))
  }

  fn set_effect_at(state: &mut AppState, row: usize, track: usize, value: u8) {
    state.focus.row_index = row;
    state.focus.track_index = track;
    state.set_focused_note_effect(Some(Effect::Note(NoteEffect::Delay(
      TwoDigits::new(value).unwrap(),
    ))));
  }

  fn rectangle(state: &AppState, row: usize, track: usize) -> Vec<Vec<Option<Slot>>> {
    (row..row + 2)
      .map(|r| {
        (track..track + 2)
          .map(|t| state.get_current_pattern().get_slot(r, t))
          .collect()
      })
      .collect()
  }

  #[test]
  fn cut_copies_before_clearing_and_undoes_the_whole_reverse_selection() {
    let mut state = song();
    set_effect_at(&mut state, 1, 1, 37);
    state.set_pattern_selection(PatternPosition {
      row_index: 0,
      track_index: 0,
    });
    let original = rectangle(&state, 0, 0);
    let history_len = state.undo_history().len();
    let mut clipboard = TestClipboard {
      fail_write: true,
      ..Default::default()
    };

    assert!(cut(&mut state, &mut clipboard).is_err());
    assert_eq!(rectangle(&state, 0, 0), original);
    assert_eq!(state.undo_history().len(), history_len);

    clipboard.fail_write = false;
    let transaction = cut(&mut state, &mut clipboard).unwrap().unwrap();
    assert_eq!(transaction.events().count(), 2);
    assert_eq!(read(&mut clipboard).unwrap().rows(), original);
    assert_eq!(rectangle(&state, 0, 0), vec![vec![None; 2]; 2]);
    assert_eq!(state.undo_history().len(), history_len + 1);
    assert!(state.undo().unwrap());
    assert_eq!(rectangle(&state, 0, 0), original);
    assert!(state.redo().unwrap());
    assert_eq!(rectangle(&state, 0, 0), vec![vec![None; 2]; 2]);
  }

  #[test]
  fn cut_without_selection_copies_the_focused_slot_and_empty_cut_is_a_noop() {
    let mut state = crate::state::test_state();
    let original = state.get_current_pattern().get_slot(0, 0);
    let mut clipboard = TestClipboard::default();
    assert!(cut(&mut state, &mut clipboard).unwrap().is_some());
    assert_eq!(read(&mut clipboard).unwrap().rows(), &[vec![original]]);
    assert!(cut(&mut state, &mut clipboard).unwrap().is_none());
    assert_eq!(read(&mut clipboard).unwrap().rows(), &[vec![None]]);
    assert_eq!(state.undo_history().len(), 1);
    assert!(state.undo().unwrap());
    assert!(state.get_current_pattern().get_slot(0, 0).is_some());
  }

  fn repeated_pattern_with_cursor() -> AppState {
    let mut state = song();
    state.test_sequence_mut().duplicate_focused_title();
    state.focus.row_index = 1;
    state.focus.track_index = 1;
    state
  }

  fn assert_history_returns_to_cursor(state: &mut AppState, transaction: &Transaction) {
    assert!(!transaction.history_focus_unavailable(state, true));
    for undo in [true, false] {
      // Move to the other occurrence and a different slot before each replay.
      *state.sequence_focus_mut() = 0;
      state.focus.row_index = 7;
      state.focus.track_index = 3;
      assert!(if undo {
        state.undo().unwrap()
      } else {
        state.redo().unwrap()
      });
      assert_eq!(
        (
          state.sequence().focus_index,
          state.focus.row_index,
          state.focus.track_index
        ),
        (1, 1, 1)
      );
    }
  }

  #[test]
  fn cut_history_restores_cursor_at_end_of_reverse_selection() {
    let mut state = repeated_pattern_with_cursor();
    // The cursor slot is empty; only the selection's opposite corner changes.
    state.set_pattern_selection(PatternPosition {
      row_index: 0,
      track_index: 0,
    });
    let selection = state.pattern_selection();
    let transaction = cut(&mut state, &mut TestClipboard::default())
      .unwrap()
      .unwrap();
    assert_history_returns_to_cursor(&mut state, &transaction);
    assert_eq!(state.pattern_selection(), selection);
  }

  #[test]
  fn paste_history_restores_cursor_even_when_first_slot_is_unchanged() {
    for mix in [false, true] {
      let mut state = repeated_pattern_with_cursor();
      let mut clipboard = TestClipboard::with_slots(vec![vec![None, None], vec![None, effect(37)]]);
      let transaction = paste(&mut state, &mut clipboard, mix).unwrap().unwrap();
      assert_history_returns_to_cursor(&mut state, &transaction);
    }
  }

  fn cut_transaction_with_unchanged_cursor() -> (AppState, Transaction) {
    let mut source = song();
    source.focus.row_index = 1;
    source.focus.track_index = 1;
    source.set_pattern_selection(PatternPosition {
      row_index: 0,
      track_index: 0,
    });
    let target = source.clone();
    let transaction = cut(&mut source, &mut TestClipboard::default())
      .unwrap()
      .unwrap();
    (target, transaction)
  }

  #[test]
  fn external_clipboard_history_does_not_guess_repeated_occurrence() {
    let (mut ambiguous, transaction) = cut_transaction_with_unchanged_cursor();
    ambiguous.test_sequence_mut().duplicate_focused_title();
    ambiguous.apply_transaction(&transaction).unwrap();
    assert!(
      ambiguous
        .undo_history()
        .last()
        .unwrap()
        .history_focus_unavailable(&ambiguous, true)
    );
  }

  #[test]
  fn external_clipboard_history_preserves_cursor_for_unique_occurrence() {
    let (mut target, transaction) = cut_transaction_with_unchanged_cursor();
    target.apply_transaction(&transaction).unwrap();
    *target.sequence_focus_mut() = 1;
    target.focus.row_index = 4;
    target.focus.track_index = 3;
    assert!(target.undo().unwrap());
    assert_eq!(
      (
        target.sequence().focus_index,
        target.focus.row_index,
        target.focus.track_index
      ),
      (0, 1, 1)
    );
  }

  #[test]
  fn paste_modes_replace_or_skip_empty_slots_and_undo_atomically() {
    for mix in [false, true] {
      let mut state = song();
      for (row, track, value) in [(2, 1, 11), (2, 2, 12), (3, 1, 13), (3, 2, 14)] {
        set_effect_at(&mut state, row, track, value);
      }
      let before = rectangle(&state, 2, 1);
      let note = state.get_current_pattern().get_slot(0, 0);
      let source = vec![vec![note.clone(), None], vec![effect(37), None]];
      let mut clipboard = TestClipboard::with_slots(source);
      state.focus.row_index = 2;
      state.focus.track_index = 1;
      let history_len = state.undo_history().len();
      let transaction = paste(&mut state, &mut clipboard, mix).unwrap().unwrap();
      assert_eq!(transaction.events().count(), if mix { 2 } else { 4 });
      let expected = vec![
        vec![note, if mix { effect(12) } else { None }],
        vec![effect(37), if mix { effect(14) } else { None }],
      ];
      assert_eq!(rectangle(&state, 2, 1), expected);
      assert_eq!(state.undo_history().len(), history_len + 1);
      assert!(paste(&mut state, &mut clipboard, mix).unwrap().is_none());
      assert_eq!(state.undo_history().len(), history_len + 1);
      assert!(state.undo().unwrap());
      assert_eq!(rectangle(&state, 2, 1), before);
      assert!(state.redo().unwrap());
      assert_eq!(rectangle(&state, 2, 1), expected);
    }
  }

  #[test]
  fn paste_clips_rows_and_tracks_without_extending_the_pattern() {
    // The fixture has eight rows and four tracks; exercise each boundary and both together.
    for (row, track, count, last_row, last_track, last_value) in
      [(7, 1, 2, 7, 2, 2), (2, 3, 2, 3, 3, 3), (7, 3, 1, 7, 3, 1)]
    {
      let mut state = song();
      state.focus.row_index = row;
      state.focus.track_index = track;
      let source = vec![vec![effect(1), effect(2)], vec![effect(3), effect(4)]];
      let mut clipboard = TestClipboard::with_slots(source);
      let transaction = paste(&mut state, &mut clipboard, false).unwrap().unwrap();
      assert_eq!(transaction.events().count(), count);
      assert_eq!(state.get_current_pattern().get_slot(row, track), effect(1));
      assert_eq!(
        state.get_current_pattern().get_slot(last_row, last_track),
        effect(last_value)
      );
      assert_eq!(state.get_current_pattern().num_rows.get(), 8);
      assert!(state.get_current_pattern().tracks.len() <= 4);
      assert!(state.undo().unwrap());
      assert_eq!(state.get_current_pattern().get_slot(row, track), None);
      assert!(state.redo().unwrap());
      assert_eq!(state.get_current_pattern().get_slot(row, track), effect(1));
    }
  }

  #[test]
  fn no_op_and_failed_clipboard_operations_preserve_redo() {
    let mut state = crate::state::test_state();
    state.set_focused_note_effect(Some(Effect::Note(NoteEffect::Delay(
      TwoDigits::new(1).unwrap(),
    ))));
    assert!(state.undo().unwrap());
    let before = state.get_current_pattern().get_slot(0, 0);
    let mut clipboard = TestClipboard::with_slots(vec![vec![None]]);
    clipboard.fail_write = true;
    assert!(paste(&mut state, &mut clipboard, true).unwrap().is_none());
    assert!(cut(&mut state, &mut clipboard).is_err());
    assert_eq!(state.get_current_pattern().get_slot(0, 0), before);
    assert_eq!(state.redo_history().len(), 1);
    assert!(state.redo().unwrap());
  }

  #[test]
  fn stale_rectangle_transaction_does_not_apply_earlier_slots() {
    let mut state = song();
    let slots = ClipboardSlots::new(vec![vec![effect(1), effect(2)]]).unwrap();
    let transaction = Command::EditRectangle {
      target: SlotTarget {
        pattern_index: state.get_current_pattern_index(),
        row_index: 2,
        track_index: 0,
      },
      slots,
      edit: RectangleEdit::Replace,
    }
    .prepare(&state)
    .unwrap()
    .unwrap();
    // Make the second event stale so the first event must be rolled back.
    set_effect_at(&mut state, 2, 1, 9);
    let history_len = state.undo_history().len();

    assert!(state.apply_transaction(&transaction).is_err());
    assert_eq!(state.get_current_pattern().get_slot(2, 0), None);
    assert_eq!(state.get_current_pattern().get_slot(2, 1), effect(9));
    assert_eq!(state.undo_history().len(), history_len);
  }

  #[test]
  fn paste_failures_leave_document_and_history_unchanged() {
    let mut state = crate::state::test_state();
    let before = state.get_current_pattern().get_slot(0, 0);
    let mut clipboard = TestClipboard {
      text: "invalid".to_owned(),
      fail_read: true,
      ..Default::default()
    };
    assert!(paste(&mut state, &mut clipboard, false).is_err());
    clipboard.fail_read = false;
    assert!(paste(&mut state, &mut clipboard, true).is_err());
    assert_eq!(state.get_current_pattern().get_slot(0, 0), before);
    assert!(state.undo_history().is_empty());
    assert!(!state.has_unsaved_changes());
  }
}
