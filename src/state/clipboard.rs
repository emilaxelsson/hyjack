//! Validated, versioned clipboard data for rectangular pattern slots.
//!
//! Keep the system clipboard alive while its contents are needed: on X11 and
//! Wayland, dropping the last clipboard handle can relinquish ownership.

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use super::AppState;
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
pub fn copy(state: &AppState, clipboard: &mut impl Clipboard) -> Result<()> {
  let text = ClipboardSlots::from_state(state)?.encode()?;
  clipboard
    .set_text(text)
    .context("failed to write system clipboard")
}

/// Read and validate all clipboard contents before any document edit is attempted.
pub fn read(clipboard: &mut impl Clipboard) -> Result<ClipboardSlots> {
  let text = clipboard
    .get_text()
    .context("failed to read system clipboard")?;
  ClipboardSlots::decode(&text)
}

#[cfg(test)]
mod tests {
  use anyhow::bail;
  use serde_json::json;

  use super::*;
  use crate::state::pattern::{Effect, Octave, Semitone};
  use crate::utils::TwoDigits;

  #[derive(Default)]
  struct TestClipboard {
    text: String,
    fail_read: bool,
    fail_write: bool,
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
    state.set_focused_note_effect(Some(Effect::Delay(TwoDigits::new(37).unwrap())));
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
          Some(Slot::OnlyEffect(Effect::Delay(TwoDigits::new(37).unwrap()))),
          None
        ],
        vec![None, None],
      ]
    );
  }

  #[test]
  fn copies_only_focused_slot_without_selection() {
    let mut state = crate::state::test_state();
    state.set_focused_note_effect(Some(Effect::SetTempo(TwoDigits::new(12).unwrap())));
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
}
