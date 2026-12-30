use std::io;
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::Result;
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::Size;
use ratatui::style::Style;
use tui_scrollview::ScrollViewState;

use crate::player::{MidiSink, Player};
use crate::state::clipboard::{self, Clipboard, SystemClipboard};
use crate::state::edit::{ElementEdit, Event as EditEvent, SequenceEdit};
use crate::state::editor_settings::EditorSettingFocus;
use crate::state::instruments::InstrumentIndex;
use crate::state::pattern::{
  Effect, Note, NoteEffect, Octave, PatternPosition, Semitone, SongEffect, TrackColumn,
};
use crate::state::{AppState, DELETE_LAST_SONG_PATTERN_ERROR};
use crate::terminal::{TerminalSession, draw_with_cursor};
use crate::ui::common::{Component, ComponentAction, UIMode};
use crate::ui::component::input_dialog::InputDialog;
use crate::ui::component::instrument_list::InstrumentList;
use crate::ui::render::pattern::scroll_cursor_into_view;
use crate::ui::render::style::{ERROR_BANNER_STYLE, INFO_BANNER_STYLE};
use crate::ui::render::{DrawState, draw_ui, scroll_focused_sequence_into_view};
use crate::utils::TwoDigits;

const BANNER_TIMEOUT: Duration = Duration::from_millis(1400);
const MAX_EVENT_POLL_TIMEOUT: Duration = Duration::from_millis(100);
const HISTORY_DISPLAY_LIMIT: usize = 6;

#[derive(Clone, Copy)]
struct Viewports {
  sequence_height: u16,
  pattern_size: Size,
}

struct Banner {
  text: String,
  style: Style,
  expires_at: Instant,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ViewportSync {
  #[default]
  None,
  Pattern,
  Sequence,
  PatternAndSequence,
  PlayerPosition,
}

#[derive(Default)]
struct HandleEventResult {
  /// Whether the event was handled by the UI. Intended for testing.
  handled: bool,
  quit: bool,
  delete_pattern: bool,
  new_mode: Option<UIMode>,
  banner: Option<Banner>,
  dialog: Option<InputDialog<AppState>>,
  viewport_sync: ViewportSync,
}

struct EventContext<'a> {
  sequence_scroll_state: &'a mut ScrollViewState,
  pattern_scroll_state: &'a mut ScrollViewState,
  viewports: Viewports,
  optional_dialog: &'a mut Option<InputDialog<AppState>>,
  song_file_path: &'a Path,
  player: &'a mut Player,
  midi: &'a mut dyn MidiSink,
  clipboard: &'a mut dyn Clipboard,
  now: Instant,
  show_history: bool,
}

/// Open on first use and retain ownership until the application exits, including on X11/Wayland.
#[derive(Default)]
struct SessionClipboard(Option<SystemClipboard>);

impl SessionClipboard {
  fn get(&mut self) -> Result<&mut SystemClipboard> {
    match &mut self.0 {
      Some(clipboard) => Ok(clipboard),
      slot @ None => Ok(slot.insert(SystemClipboard::new()?)),
    }
  }
}

impl Clipboard for SessionClipboard {
  fn get_text(&mut self) -> Result<String> {
    self.get()?.get_text()
  }

  fn set_text(&mut self, text: String) -> Result<()> {
    self.get()?.set_text(text)
  }
}

impl Banner {
  fn with_timeout(text: String, style: Style, timeout: Duration) -> Self {
    Self {
      text,
      style,
      expires_at: Instant::now() + timeout,
    }
  }

  fn save_failure(path: &Path, error: &anyhow::Error) -> Banner {
    Banner::with_timeout(
      format!("Failure saving {}: {}", path.display(), error),
      ERROR_BANNER_STYLE,
      BANNER_TIMEOUT,
    )
  }

  fn is_expired(&self) -> bool {
    Instant::now() >= self.expires_at
  }
}

fn pattern_title_dialog(state: &AppState) -> InputDialog<AppState> {
  let current_title = state.get_current_pattern().title.clone();
  InputDialog {
    title: " Rename Pattern ".to_string(),
    label: "Pattern title".to_string(),
    cursor_index: current_title.chars().count(),
    input: current_title,
    error: None,
    on_submit: AppState::rename_focused_pattern,
  }
}

fn note_key_to_pitch(ch: char) -> Option<(Semitone, i16)> {
  let pitch = match ch.to_ascii_lowercase() {
    'a' => 0,
    'w' => 1,
    's' => 2,
    'e' => 3,
    'd' => 4,
    'f' => 5,
    't' => 6,
    'g' => 7,
    'y' => 8,
    'h' => 9,
    'u' => 10,
    'j' => 11,
    'k' => 12,
    'o' => 13,
    'l' => 14,
    'p' => 15,
    _ => return None,
  };
  Some((Semitone(pitch % 12), i16::from(pitch / 12)))
}

fn can_type_note(modifiers: KeyModifiers) -> bool {
  !modifiers.contains(KeyModifiers::CONTROL)
    && !modifiers.contains(KeyModifiers::ALT)
    && !modifiers.contains(KeyModifiers::SUPER)
}

fn is_sequence_navigation(code: KeyCode) -> bool {
  matches!(
    code,
    KeyCode::Up
      | KeyCode::Down
      | KeyCode::PageUp
      | KeyCode::PageDown
      | KeyCode::Home
      | KeyCode::End
  )
}

fn is_pattern_selection_navigation(code: KeyCode) -> bool {
  is_sequence_navigation(code) || matches!(code, KeyCode::Left | KeyCode::Right)
}

/// Keep the original anchor while Shift navigation moves the cursor.
fn pattern_selection_anchor(state: &mut AppState, key: KeyEvent) -> Option<PatternPosition> {
  if key.modifiers.contains(KeyModifiers::SHIFT) && is_pattern_selection_navigation(key.code) {
    Some(state.pattern_selection().map_or_else(
      || PatternPosition::from(&state.focus),
      |selection| selection.anchor,
    ))
  } else {
    // Shift+Tab is previous-track navigation, not selection navigation.
    if is_pattern_selection_navigation(key.code)
      || matches!(key.code, KeyCode::Tab | KeyCode::BackTab)
    {
      state.clear_pattern_selection();
    }
    None
  }
}

fn handle_edit_sequence_event(
  state: &mut AppState,
  viewports: Viewports,
  key: event::KeyEvent,
) -> HandleEventResult {
  if is_sequence_navigation(key.code) {
    state.clear_pattern_selection();
  }
  let mut new_mode: Option<UIMode> = None;
  let mut banner: Option<Banner> = None;
  let mut dialog: Option<InputDialog<AppState>> = None;
  let mut viewport_sync = ViewportSync::None;
  let mut handled = false;
  let mut delete_pattern = false;

  match key.code {
    KeyCode::Up => {
      handled = true;
      if key.modifiers == KeyModifiers::CONTROL {
        state
          .edit_focused_sequence(SequenceEdit::MoveUp)
          .expect("sequence focus must be valid");
      } else {
        state.to_previous_sequence_title();
      }
      viewport_sync = ViewportSync::Sequence;
    }
    KeyCode::Down => {
      handled = true;
      if key.modifiers == KeyModifiers::CONTROL {
        if let Err(reason) = state.edit_focused_sequence(SequenceEdit::MoveDown) {
          banner = Some(Banner::with_timeout(
            reason.to_string(),
            ERROR_BANNER_STYLE,
            BANNER_TIMEOUT,
          ));
        }
      } else {
        state.to_next_sequence_title();
      }
      viewport_sync = ViewportSync::Sequence;
    }
    KeyCode::PageUp => {
      handled = true;
      state.to_previous_sequence_page(usize::from(viewports.sequence_height));
      viewport_sync = ViewportSync::Sequence;
    }
    KeyCode::PageDown => {
      handled = true;
      state.to_next_sequence_page(usize::from(viewports.sequence_height));
      viewport_sync = ViewportSync::Sequence;
    }
    KeyCode::Home => {
      handled = true;
      state.to_first_sequence_title();
      viewport_sync = ViewportSync::Sequence;
    }
    KeyCode::End => {
      handled = true;
      state.to_last_sequence_title();
      viewport_sync = ViewportSync::Sequence;
    }
    KeyCode::Char('d') if key.modifiers == KeyModifiers::NONE => {
      handled = true;
      state
        .edit_focused_sequence(SequenceEdit::Duplicate)
        .expect("sequence focus must be valid");
      viewport_sync = ViewportSync::Sequence;
    }
    KeyCode::Char('d') if key.modifiers == KeyModifiers::CONTROL => {
      handled = true;
      state.duplicate_focused_pattern();
      viewport_sync = ViewportSync::Sequence;
    }
    KeyCode::Insert if key.modifiers == KeyModifiers::CONTROL => {
      handled = true;
      state.insert_new_pattern();
      viewport_sync = ViewportSync::Sequence;
    }
    KeyCode::Delete if key.modifiers == KeyModifiers::CONTROL => {
      handled = true;
      delete_pattern = true;
    }
    KeyCode::Delete => {
      handled = true;
      let remove_error = state.edit_focused_sequence(SequenceEdit::Remove).err();
      viewport_sync = ViewportSync::Sequence;

      if let Some(reason) = remove_error {
        banner = Some(Banner::with_timeout(
          reason.to_string(),
          ERROR_BANNER_STYLE,
          BANNER_TIMEOUT,
        ));
      }
    }
    KeyCode::F(2) => {
      handled = true;
      dialog = Some(pattern_title_dialog(state));
    }
    KeyCode::F(4) | KeyCode::Enter => {
      handled = true;
      new_mode = Some(UIMode::EditPattern);
    }
    _ => {}
  }

  HandleEventResult {
    handled,
    quit: false,
    delete_pattern,
    new_mode,
    banner,
    dialog,
    viewport_sync,
  }
}

fn handle_edit_pattern_event(
  state: &mut AppState,
  pattern_scroll_state: &mut ScrollViewState,
  player: &mut Player,
  midi: &mut dyn MidiSink,
  key: event::KeyEvent,
) -> Result<HandleEventResult> {
  let mut new_mode: Option<UIMode> = None;
  let mut dialog: Option<InputDialog<AppState>> = None;
  let mut viewport_sync = ViewportSync::None;
  let mut handled = false;
  let previous_sequence_index = state.sequence().focus_index;
  let selection_anchor = pattern_selection_anchor(state, key);
  let selecting = selection_anchor.is_some();

  match key.code {
    KeyCode::Up => {
      if key.modifiers == KeyModifiers::CONTROL {
        pattern_scroll_state.scroll_up();
      } else if selecting {
        state.focus.to_previous_row();
        viewport_sync = ViewportSync::Pattern;
      } else {
        state.to_previous_pattern_row();
        viewport_sync = ViewportSync::Pattern;
      }
      handled = true;
    }
    KeyCode::Down => {
      if key.modifiers == KeyModifiers::CONTROL {
        pattern_scroll_state.scroll_down();
      } else if selecting {
        if state.focus.row_index + 1 < state.get_current_pattern().num_rows.get() {
          state.focus.row_index += 1;
        }
        viewport_sync = ViewportSync::Pattern;
      } else {
        state.to_next_pattern_row();
        viewport_sync = ViewportSync::Pattern;
      }
      handled = true;
    }
    KeyCode::PageUp => {
      if selecting {
        state.to_first_pattern_row();
      } else {
        state.page_up_pattern();
      }
      viewport_sync = ViewportSync::Pattern;
      handled = true;
    }
    KeyCode::PageDown => {
      if selecting {
        state.to_last_pattern_row();
      } else {
        state.page_down_pattern();
      }
      viewport_sync = ViewportSync::Pattern;
      handled = true;
    }
    KeyCode::Home => {
      if selecting && key.modifiers.contains(KeyModifiers::CONTROL) {
        state.to_first_pattern_row();
      } else if key.modifiers == KeyModifiers::CONTROL {
        state.to_first_song_row();
      } else {
        state.to_first_pattern_column();
      }
      viewport_sync = ViewportSync::Pattern;
      handled = true;
    }
    KeyCode::End => {
      if selecting && key.modifiers.contains(KeyModifiers::CONTROL) {
        state.to_last_pattern_row();
      } else if key.modifiers == KeyModifiers::CONTROL {
        state.to_last_song_or_pool_row();
      } else {
        state.to_last_pattern_column();
      }
      viewport_sync = ViewportSync::Pattern;
      handled = true;
    }
    KeyCode::BackTab | KeyCode::Tab if key.modifiers.contains(KeyModifiers::SHIFT) => {
      state.to_previous_pattern_track();
      viewport_sync = ViewportSync::Pattern;
      handled = true;
    }
    KeyCode::Tab => {
      state.to_next_pattern_track();
      viewport_sync = ViewportSync::Pattern;
      handled = true;
    }
    KeyCode::Left => {
      if key.modifiers == KeyModifiers::CONTROL {
        pattern_scroll_state.scroll_left();
      } else {
        state.to_previous_pattern_field();
        viewport_sync = ViewportSync::Pattern;
      }
      handled = true;
    }
    KeyCode::Right => {
      if key.modifiers == KeyModifiers::CONTROL {
        pattern_scroll_state.scroll_right();
      } else {
        state.to_next_pattern_field();
        viewport_sync = ViewportSync::Pattern;
      }
      handled = true;
    }
    KeyCode::F(2) => {
      dialog = Some(pattern_title_dialog(state));
      handled = true;
    }
    KeyCode::F(3) => {
      let transaction = state.edit_focused_sequence(SequenceEdit::ClearLoop)?;
      state.clear_pattern_selection();
      if transaction.is_some() {
        state.update_latest_history_selection();
      }
      new_mode = Some(UIMode::EditSequence);
      handled = true;
    }
    KeyCode::Esc => {
      state.clear_pattern_selection();
      handled = true;
    }
    KeyCode::Insert if key.modifiers == KeyModifiers::CONTROL => {
      state.insert_new_pattern();
      viewport_sync = ViewportSync::PatternAndSequence;
      handled = true;
    }
    KeyCode::Delete if key.modifiers == KeyModifiers::CONTROL => {
      if state.pattern_selection().is_some() {
        state.clear_selected_slots()?;
      } else {
        state.clear_focused_slot();
      }
      handled = true;
    }
    KeyCode::Delete => {
      if state.pattern_selection().is_some() {
        state.remove_selected_notes()?;
      } else if state.focus.track_column == TrackColumn::Effect {
        state.set_focused_note_effect(None);
      } else {
        state.remove_focused_note();
      }
      handled = true;
    }
    KeyCode::Enter => {
      if key.modifiers == KeyModifiers::CONTROL {
        state.copy_focused_note_attributes_to_editor_settings();
      } else {
        new_mode = Some(UIMode::EditPatternElement);
      }
      handled = true;
    }
    KeyCode::Char('z') => {
      new_mode = Some(UIMode::EditSetting(EditorSettingFocus::Octave));
      handled = true;
    }
    KeyCode::Char('x') => {
      new_mode = Some(UIMode::EditSetting(EditorSettingFocus::Velocity));
      handled = true;
    }
    KeyCode::Char('c') => {
      new_mode = Some(UIMode::EditSetting(EditorSettingFocus::Step));
      handled = true;
    }
    KeyCode::Char('v') => {
      new_mode = Some(UIMode::EditSetting(EditorSettingFocus::Instrument));
      handled = true;
    }
    KeyCode::Char('l') if key.modifiers == KeyModifiers::CONTROL => {
      state.edit_focused_sequence(SequenceEdit::ExtendLoop)?;
      handled = true;
    }
    KeyCode::Char('l') if key.modifiers == (KeyModifiers::CONTROL | KeyModifiers::SHIFT) => {
      state.edit_focused_sequence(SequenceEdit::ClearLoop)?;
      handled = true;
    }
    KeyCode::Char(ch)
      if state.focus.track_column == TrackColumn::Effect
        && matches!(ch.to_ascii_lowercase(), 't' | 'd' | 'e')
        && can_type_note(key.modifiers) =>
    {
      let value = TwoDigits::new(0).unwrap();
      let effect = match ch.to_ascii_lowercase() {
        't' => Effect::Song(SongEffect::SetTempo(value)),
        'd' => Effect::Note(NoteEffect::Delay(value)),
        'e' => Effect::Note(NoteEffect::Advance(value)),
        _ => unreachable!(),
      };
      state.set_focused_note_effect(Some(effect));
      handled = true;
    }
    KeyCode::Char(ch)
      if state.focus.track_column == TrackColumn::Effect
        && ch.is_ascii_digit()
        && can_type_note(key.modifiers) =>
    {
      if let Some(digit) = ch.to_digit(10) {
        state.set_focused_note_effect_digit(digit as u8, Instant::now());
        handled = true;
      }
    }
    KeyCode::Char(ch)
      if state.focus.track_column == TrackColumn::Instrument
        && ch.is_ascii_digit()
        && can_type_note(key.modifiers) =>
    {
      if let Some(digit) = ch.to_digit(10) {
        state.set_focused_note_instrument_digit(digit as u8, Instant::now());
        handled = true;
      }
    }
    KeyCode::Char(ch)
      if state.focus.track_column == TrackColumn::Velocity
        && ch.is_ascii_digit()
        && can_type_note(key.modifiers) =>
    {
      if let Some(digit) = ch.to_digit(10) {
        state.set_focused_note_velocity_digit(digit as u8, Instant::now());
        handled = true;
      }
    }
    KeyCode::Char(ch)
      if !key
        .modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::SUPER) =>
    {
      // Traditional terminals report Shift through the uppercase character.
      let shifted = key.modifiers.contains(KeyModifiers::SHIFT) || ch.is_ascii_uppercase();
      let alt = key.modifiers.contains(KeyModifiers::ALT);
      if (!alt || shifted)
        && let Some((semitone, key_octave)) = note_key_to_pitch(ch)
      {
        let mut note = state.editor_settings.make_note(semitone);
        let modifier_octave = if shifted { if alt { -1 } else { 1 } } else { 0 };
        note.octave = Octave(
          (i16::from(note.octave.0) + key_octave + modifier_octave)
            .clamp(0, i16::from(Note::MAX_OCTAVE)) as u8,
        );
        note.velocity = state
          .instruments()
          .snap_velocity(note.instrument, note.velocity);
        player.emit_note_on(state.instruments(), &note, midi)?;
        let history_len = state.undo_history().len();
        state.set_focused_note(note);
        state.step_rows();
        if state.undo_history().len() > history_len {
          state.update_latest_history_selection();
        }
        handled = true;
      }
    }
    _ => {}
  }

  if let Some(anchor) = selection_anchor {
    state.set_pattern_selection(anchor);
  }

  // Pattern navigation can cross a sequence boundary.
  if state.sequence().focus_index != previous_sequence_index {
    viewport_sync = ViewportSync::PatternAndSequence;
  }

  Ok(HandleEventResult {
    handled,
    quit: false,
    delete_pattern: false,
    new_mode,
    banner: None,
    dialog,
    viewport_sync,
  })
}

#[cfg(test)]
mod tests {
  use ratatui::backend::TestBackend;

  use super::*;
  use crate::player::{MIDI_NOTE_OFF, MIDI_NOTE_ON, MIDI_PROGRAM_CHANGE, SilentMidiSink};
  use crate::state::edit::{Command, SlotEdit, SlotTarget};
  use crate::state::instruments::{InstrumentMetadata, InstrumentName, Instruments};
  use crate::state::minimal_song;
  use crate::state::pattern::{Effect, Note, Octave, Pattern, Slot, Track, TrackColumn, Velocity};
  use crate::utils::NonEmptyExt;

  #[derive(Default)]
  struct TestClipboard {
    text: String,
    fail_read: bool,
    fail_write: bool,
    reads: usize,
    writes: usize,
  }

  impl Clipboard for TestClipboard {
    fn get_text(&mut self) -> Result<String> {
      self.reads += 1;
      anyhow::ensure!(!self.fail_read, "test read failure");
      Ok(self.text.clone())
    }

    fn set_text(&mut self, text: String) -> Result<()> {
      self.writes += 1;
      anyhow::ensure!(!self.fail_write, "test write failure");
      self.text = text;
      Ok(())
    }
  }

  struct RecordingMidiSink(Vec<Vec<u8>>);

  impl MidiSink for RecordingMidiSink {
    fn send(&mut self, message: &[u8]) -> Result<()> {
      self.0.push(message.to_vec());
      Ok(())
    }
  }

  fn assert_player_warning(player: &mut Player, message: &str) {
    let banner = take_player_banner(player).expect("expected mapping warning banner");
    assert!(
      banner.text.contains(message),
      "unexpected banner: {}",
      banner.text
    );
    assert_eq!(banner.style, ERROR_BANNER_STYLE);
  }

  fn edit_pattern_key(state: &mut AppState, key: KeyEvent) {
    handle_edit_pattern_event(
      state,
      &mut ScrollViewState::default(),
      &mut Player::default(),
      &mut SilentMidiSink,
      key,
    )
    .unwrap();
  }

  fn select_with_key(state: &mut AppState, code: KeyCode) {
    edit_pattern_key(state, KeyEvent::new(code, KeyModifiers::SHIFT));
  }

  fn tempo(value: u8) -> Effect {
    Effect::Song(SongEffect::SetTempo(TwoDigits::new(value).unwrap()))
  }

  fn delay(value: u8) -> Effect {
    Effect::Note(NoteEffect::Delay(TwoDigits::new(value).unwrap()))
  }

  fn advance(value: u8) -> Effect {
    Effect::Note(NoteEffect::Advance(TwoDigits::new(value).unwrap()))
  }

  fn example_effects() -> [Effect; 3] {
    [tempo(20), delay(3), advance(3)]
  }

  struct FailingMidiSink;

  impl MidiSink for FailingMidiSink {
    fn send(&mut self, _message: &[u8]) -> Result<()> {
      anyhow::bail!("MIDI send failed")
    }
  }

  fn test_state() -> AppState {
    serde_json::from_str(include_str!("../tests/test.json")).unwrap()
  }

  /// Dispatch a player-mode key through the normal event handler, without applying its
  /// returned viewport synchronization. The caller can inspect or apply the result.
  fn player_key_event(
    state: &mut AppState,
    player: &mut Player,
    midi: &mut dyn MidiSink,
    key: KeyEvent,
    song_file_path: &Path,
    now: Instant,
  ) -> HandleEventResult {
    try_player_key_event(state, player, midi, key, song_file_path, now).unwrap()
  }

  fn try_player_key_event(
    state: &mut AppState,
    player: &mut Player,
    midi: &mut dyn MidiSink,
    key: KeyEvent,
    song_file_path: &Path,
    now: Instant,
  ) -> Result<HandleEventResult> {
    let mut sequence_scroll_state = ScrollViewState::default();
    let mut pattern_scroll_state = ScrollViewState::default();
    let mut dialog = None;
    let mut context = EventContext {
      sequence_scroll_state: &mut sequence_scroll_state,
      pattern_scroll_state: &mut pattern_scroll_state,
      viewports: Viewports {
        sequence_height: 1,
        pattern_size: Size::new(1, 1),
      },
      optional_dialog: &mut dialog,
      song_file_path,
      player,
      midi,
      clipboard: &mut TestClipboard::default(),
      now,
      show_history: false,
    };
    handle_event(
      &UIMode::Player {
        previous_mode: Box::new(UIMode::EditPattern),
      },
      Event::Key(key),
      state,
      &mut context,
    )
  }

  /// Build five two-row song patterns with distinct pitches on every row.
  /// From the middle pattern, adjacent and endpoint jumps have different destinations.
  /// At 120 BPM and four rows per beat, each row lasts 125 ms; the distinct pitches
  /// reveal whether MIDI scheduling follows the player position after a jump.
  fn navigation_song() -> AppState {
    let mut state = minimal_song();
    let mut note = crate::state::test_state().patterns()[0]
      .get_note(0, 0)
      .unwrap();
    state.test_patterns_mut()[0].num_rows = std::num::NonZero::new(2).unwrap();
    let template = state.patterns()[0].clone();
    for sequence_index in 0..5 {
      let mut pattern = template.clone();
      pattern.title = format!("Pattern {sequence_index}");
      note.semitone = Semitone((sequence_index * 2) as u8);
      let first_note = note.clone();
      note.semitone.0 += 1;
      pattern.tracks.push(Track {
        notes: vec![Some(Slot::Note(first_note)), Some(Slot::Note(note.clone()))],
      });
      if sequence_index == 0 {
        state.test_patterns_mut()[0] = pattern;
        state.test_sequence_mut().titles[0] = "Pattern 0".to_owned();
      } else {
        state.test_sequence_mut().titles.push(pattern.title.clone());
        state.test_patterns_mut().push(pattern);
      }
    }
    state.test_sequence_mut().end_of_song = 4;
    state
  }

  fn layered_navigation_song() -> AppState {
    let mut state = navigation_song();
    *state.test_instruments_mut() = Instruments::DirectMapped(vec![InstrumentMetadata {
      name: InstrumentName("Layered".to_owned()),
      state: Default::default(),
      velocity_boundaries: vec![0.2, 0.4, 0.8],
    }]);
    let mut note = state.patterns()[0].get_note(0, 0).unwrap();
    // Saving snaps 70 to the nearest layer midpoint, 60.
    note.velocity = Velocity(70);
    state.test_patterns_mut()[0].tracks[0].notes[0] = Some(Slot::Note(note));
    state
  }

  /// Check that playback follows the position selected by a jump, independently of
  /// which position that jump chooses. The old MIDI queue must not keep playing.
  fn assert_playback_follows_jump(key: KeyCode) {
    // Start on the middle pattern's second row so the old schedule would play its successor.
    let mut state = navigation_song();
    state.test_sequence_mut().focus_index = 2;
    state.focus.row_index = 1;
    let mut player = Player::default();
    let mut midi = RecordingMidiSink(Vec::new());
    let start = Instant::now();
    player.start(&state, &mut midi, start).unwrap();
    midi.0.clear();

    // Capture the resulting position rather than assuming a particular jump destination.
    player_key_event(
      &mut state,
      &mut player,
      &mut midi,
      KeyEvent::from(key),
      Path::new("unused.json"),
      start + Duration::from_millis(37),
    );
    let jumped_sequence = player.state().sequence_index;
    let jumped_row = player.state().row_index;
    assert_ne!((jumped_sequence, jumped_row), (2, 1));

    // Advance one row, including a possible pattern boundary, and compare the MIDI
    // note with the row reached from the jump destination.
    let (sequence_index, row_index) = if jumped_row == 1 {
      (
        (jumped_sequence + 1) % (state.sequence().end_of_song + 1),
        0,
      )
    } else {
      (jumped_sequence, jumped_row + 1)
    };
    player
      .tick(&state, &mut midi, start + Duration::from_millis(162))
      .unwrap();
    assert_eq!(
      (player.state().sequence_index, player.state().row_index),
      (sequence_index, row_index)
    );
    assert_eq!(
      player.state().time,
      Duration::from_millis((sequence_index as u64 * 2 + row_index as u64) * 125)
    );
    assert_eq!(
      midi.0.last(),
      Some(&vec![
        MIDI_NOTE_ON,
        36 + (sequence_index as u8 * 2) + row_index as u8,
        64
      ])
    );
  }

  #[test]
  fn playback_follows_home_jump() {
    assert_playback_follows_jump(KeyCode::Home);
  }

  #[test]
  fn playback_follows_page_up_jump() {
    assert_playback_follows_jump(KeyCode::PageUp);
  }

  #[test]
  fn playback_follows_page_down_jump() {
    assert_playback_follows_jump(KeyCode::PageDown);
  }

  #[test]
  fn player_keys_choose_their_jump_destinations() {
    for (key, target) in [
      (KeyCode::Home, 0),
      (KeyCode::PageUp, 1),
      (KeyCode::PageDown, 3),
    ] {
      let mut state = navigation_song();
      let mut player = Player::default();
      player.state_mut().sequence_index = 2;
      player.state_mut().row_index = 1;
      player_key_event(
        &mut state,
        &mut player,
        &mut SilentMidiSink,
        KeyEvent::from(key),
        Path::new("unused.json"),
        Instant::now(),
      );
      assert_eq!(
        (player.state().sequence_index, player.state().row_index),
        (target, 0),
        "{key:?}"
      );
    }
  }

  #[test]
  fn page_up_restarts_first_pattern_and_rebases_playback() {
    let mut state = navigation_song();
    state.focus.row_index = 1;
    let mut player = Player::default();
    let mut midi = RecordingMidiSink(Vec::new());
    let start = Instant::now();
    player.start(&state, &mut midi, start).unwrap();
    midi.0.clear();

    let jump = start + Duration::from_millis(50);
    let result = player_key_event(
      &mut state,
      &mut player,
      &mut midi,
      KeyEvent::from(KeyCode::PageUp),
      Path::new("unused.json"),
      jump,
    );
    assert!(result.handled);
    assert_eq!(
      (player.state().sequence_index, player.state().row_index),
      (0, 0)
    );
    assert_eq!(player.state().time, Duration::ZERO);
    assert_eq!(midi.0, vec![vec![MIDI_NOTE_ON, 36, 64]]);
    assert_eq!(
      player.next_deadline(),
      Some(jump + Duration::from_millis(125))
    );

    player
      .tick(&state, &mut midi, start + Duration::from_millis(125))
      .unwrap();
    assert_eq!(midi.0.len(), 1);
    player
      .tick(&state, &mut midi, jump + Duration::from_millis(125))
      .unwrap();
    assert_eq!(player.state().row_index, 1);
    assert_eq!(
      midi.0,
      vec![vec![MIDI_NOTE_ON, 36, 64], vec![MIDI_NOTE_ON, 37, 64]]
    );
  }

  #[test]
  fn successive_jumps_play_each_note_once_across_song_loop() {
    let mut state = navigation_song();
    state.test_sequence_mut().focus_index = 3;
    let mut player = Player::default();
    let mut midi = RecordingMidiSink(Vec::new());
    let start = Instant::now();
    player.start(&state, &mut midi, start).unwrap();
    midi.0.clear();

    for (key, millis) in [
      (KeyCode::PageDown, 25),
      (KeyCode::PageUp, 50),
      (KeyCode::PageDown, 75),
    ] {
      player_key_event(
        &mut state,
        &mut player,
        &mut midi,
        KeyEvent::from(key),
        Path::new("unused.json"),
        start + Duration::from_millis(millis),
      );
    }

    // Two 125 ms rows in the last pattern lead back to the first pattern.
    player
      .tick(&state, &mut midi, start + Duration::from_millis(325))
      .unwrap();
    assert_eq!(
      (player.state().sequence_index, player.state().row_index),
      (0, 0)
    );
    assert_eq!(player.state().time, Duration::ZERO);
    player
      .tick(&state, &mut midi, start + Duration::from_millis(450))
      .unwrap();
    assert_eq!(
      (player.state().sequence_index, player.state().row_index),
      (0, 1)
    );
    assert_eq!(
      midi.0,
      vec![
        vec![MIDI_NOTE_ON, 44, 64],
        vec![MIDI_NOTE_ON, 42, 64],
        vec![MIDI_NOTE_ON, 44, 64],
        vec![MIDI_NOTE_ON, 45, 64],
        vec![MIDI_NOTE_ON, 36, 64],
        vec![MIDI_NOTE_ON, 37, 64],
      ]
    );
  }

  #[test]
  fn player_jump_propagates_midi_errors() {
    for key in [KeyCode::Home, KeyCode::PageUp, KeyCode::PageDown] {
      let mut state = navigation_song();
      state.test_sequence_mut().focus_index = 2;
      let mut player = Player::default();
      let now = Instant::now();
      player.start(&state, &mut SilentMidiSink, now).unwrap();
      let result = try_player_key_event(
        &mut state,
        &mut player,
        &mut FailingMidiSink,
        KeyEvent::from(key),
        Path::new("unused.json"),
        now,
      );
      match result {
        Err(error) => assert_eq!(error.to_string(), "MIDI send failed", "{key:?}"),
        Ok(_) => panic!("{key:?} should propagate the MIDI error"),
      }
    }
  }

  #[test]
  fn editing_keys_do_not_modify_song_or_playback_in_player_mode() {
    let mut state = navigation_song();
    let mut player = Player::default();
    let mut midi = RecordingMidiSink(Vec::new());
    let now = Instant::now();
    player.start(&state, &mut midi, now).unwrap();
    let song_before = serde_json::to_value(&state).unwrap();
    let deadline = player.next_deadline();
    let messages = midi.0.clone();

    for key in [
      KeyCode::Char('a'),
      KeyCode::Delete,
      KeyCode::Down,
      KeyCode::F(2),
    ] {
      let result = player_key_event(
        &mut state,
        &mut player,
        &mut midi,
        KeyEvent::from(key),
        Path::new("unused.json"),
        now,
      );
      assert!(!result.handled, "{key:?}");
      assert!(result.new_mode.is_none());
      assert!(result.dialog.is_none());
      assert_eq!(result.viewport_sync, ViewportSync::None);
      assert_eq!(serde_json::to_value(&state).unwrap(), song_before);
      assert_eq!(player.next_deadline(), deadline);
      assert_eq!(midi.0, messages);
    }
  }

  #[test]
  fn space_stops_playback_and_returns_to_editor() {
    let mut state = navigation_song();
    let mut player = Player::default();
    let mut midi = RecordingMidiSink(Vec::new());
    let now = Instant::now();
    player.start(&state, &mut midi, now).unwrap();
    let messages = midi.0.clone();

    let result = player_key_event(
      &mut state,
      &mut player,
      &mut midi,
      KeyEvent::from(KeyCode::Char(' ')),
      Path::new("unused.json"),
      now,
    );
    assert!(result.handled);
    assert!(!result.quit);
    assert_eq!(result.new_mode, Some(UIMode::EditPattern));
    assert!(player.next_deadline().is_none());
    assert!(
      player
        .tick(&state, &mut midi, now + Duration::from_secs(1))
        .is_err()
    );
    assert_eq!(midi.0, messages);
  }

  /// Verify the key requests immediate synchronization and that applying it moves
  /// editor focus to the player, without waiting for the next playback tick.
  fn assert_player_navigation_syncs_viewport(key: KeyCode) {
    let mut state = navigation_song();
    state.test_sequence_mut().focus_index = 2;
    state.focus.row_index = 1;
    let mut player = Player::default();
    let mut midi = SilentMidiSink;
    player.start(&state, &mut midi, Instant::now()).unwrap();

    let result = player_key_event(
      &mut state,
      &mut player,
      &mut midi,
      KeyEvent::from(key),
      Path::new("unused.json"),
      Instant::now(),
    );
    assert!(result.handled, "{key:?} should be handled");
    assert_eq!(result.viewport_sync, ViewportSync::PlayerPosition);
    // Apply the handler's request as the event loop does.
    let mut sequence_scroll_state = ScrollViewState::default();
    let mut pattern_scroll_state = ScrollViewState::default();
    sync_viewport(
      result.viewport_sync,
      &mut state,
      &player,
      &mut sequence_scroll_state,
      &mut pattern_scroll_state,
      Viewports {
        sequence_height: 1,
        pattern_size: Size::new(1, 1),
      },
    );
    assert_eq!(state.sequence().focus_index, player.state().sequence_index);
    assert_eq!(state.focus.row_index, player.state().row_index);
  }

  #[test]
  fn home_immediately_syncs_player_viewport() {
    assert_player_navigation_syncs_viewport(KeyCode::Home);
  }

  #[test]
  fn page_up_immediately_syncs_player_viewport() {
    assert_player_navigation_syncs_viewport(KeyCode::PageUp);
  }

  #[test]
  fn page_down_immediately_syncs_player_viewport() {
    assert_player_navigation_syncs_viewport(KeyCode::PageDown);
  }

  #[test]
  /// Saving in player mode should persist the song without stopping or rescheduling playback.
  fn ctrl_s_saves_while_playing() {
    let mut state = layered_navigation_song();
    state
      .rename_song("Saved during playback".to_owned())
      .unwrap();
    let mut player = Player::default();
    let mut midi = RecordingMidiSink(Vec::new());
    player.start(&state, &mut midi, Instant::now()).unwrap();
    midi.0.clear();
    let deadline = player.next_deadline();
    let timestamp = std::time::SystemTime::now()
      .duration_since(std::time::UNIX_EPOCH)
      .unwrap()
      .as_nanos();
    let path = std::env::temp_dir().join(format!(
      "hyjack-player-save-{}-{timestamp}.json",
      std::process::id()
    ));

    let result = player_key_event(
      &mut state,
      &mut player,
      &mut midi,
      KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL),
      &path,
      Instant::now(),
    );
    // Reload the saved file to verify persistence, then remove the temporary file.
    let loaded = AppState::load_from_file(&path).unwrap();
    std::fs::remove_file(path).unwrap();

    assert!(result.handled);
    assert!(!result.quit);
    assert!(result.new_mode.is_none());
    assert!(result.banner.unwrap().text.starts_with("Saved "));
    assert_eq!(loaded.song_title(), "Saved during playback");
    assert_eq!(
      state.patterns()[0].get_note(0, 0).unwrap().velocity,
      Velocity(60)
    );
    assert_eq!(
      loaded.patterns()[0].get_note(0, 0).unwrap().velocity,
      Velocity(60)
    );
    assert!(midi.0.is_empty());
    assert_eq!(player.next_deadline(), deadline);
  }

  #[test]
  /// A failed save must be reported without leaving player mode or interrupting playback.
  fn ctrl_s_reports_save_errors_while_playing() {
    let mut state = layered_navigation_song();
    let mut player = Player::default();
    let mut midi = RecordingMidiSink(Vec::new());
    player.start(&state, &mut midi, Instant::now()).unwrap();
    midi.0.clear();
    let deadline = player.next_deadline();

    // A directory cannot be written as a song file, so this exercises the error banner.
    let result = player_key_event(
      &mut state,
      &mut player,
      &mut midi,
      KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL),
      &std::env::temp_dir(),
      Instant::now(),
    );

    assert!(result.handled);
    assert!(!result.quit);
    assert!(result.new_mode.is_none());
    assert!(result.banner.unwrap().text.starts_with("Failure saving "));
    assert_eq!(
      state.patterns()[0].get_note(0, 0).unwrap().velocity,
      Velocity(60)
    );
    assert!(midi.0.is_empty());
    assert_eq!(player.next_deadline(), deadline);
  }

  fn sequence_key(state: &mut AppState, player: &mut Player, key: KeyEvent) -> HandleEventResult {
    let mut sequence_scroll_state = ScrollViewState::default();
    let mut pattern_scroll_state = ScrollViewState::default();
    let mut dialog = None;
    let mut midi = SilentMidiSink;
    let mut context = EventContext {
      sequence_scroll_state: &mut sequence_scroll_state,
      pattern_scroll_state: &mut pattern_scroll_state,
      viewports: Viewports {
        sequence_height: 10,
        pattern_size: Size::new(40, 10),
      },
      optional_dialog: &mut dialog,
      song_file_path: Path::new("test.json"),
      player,
      midi: &mut midi,
      clipboard: &mut TestClipboard::default(),
      now: Instant::now(),
      show_history: false,
    };
    handle_event(&UIMode::EditSequence, Event::Key(key), state, &mut context).unwrap()
  }

  fn stopped_player_at_focus(state: &AppState, now: Instant) -> Player {
    let mut player = Player::default();
    player.start(state, &mut SilentMidiSink, now).unwrap();
    player.stop();
    player
  }

  fn song_with_unsaved_changes() -> AppState {
    let mut state = minimal_song();
    state.rename_song("Changed".to_owned()).unwrap();
    state
  }

  #[test]
  fn quit_without_changes_does_not_prompt() {
    let mut state = minimal_song();
    let result = save_before_quit(&mut state, Path::new("unused.json"), |_| {
      panic!("clean songs must not prompt")
    })
    .unwrap();
    assert!(matches!(result, QuitOutcome::Quit));
  }

  #[test]
  fn quitting_can_discard_unsaved_changes() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("song.json");
    let mut state = song_with_unsaved_changes();

    assert!(matches!(
      save_before_quit(&mut state, &path, |choices| {
        assert_eq!(choices, ["Save to song.json", "Don't save", "Cancel"]);
        Ok(1)
      })
      .unwrap(),
      QuitOutcome::Quit
    ));
    assert!(state.has_unsaved_changes());
    assert!(!path.exists());
  }

  #[test]
  fn quitting_can_save_unsaved_changes() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("song.json");
    let mut state = song_with_unsaved_changes();

    assert!(matches!(
      save_before_quit(&mut state, &path, |_| Ok(0)).unwrap(),
      QuitOutcome::Quit
    ));
    assert!(!state.has_unsaved_changes());
    assert_eq!(
      AppState::load_from_file(&path).unwrap().song_title(),
      "Changed"
    );
  }

  #[test]
  fn cancelling_quit_keeps_changes_and_does_not_save() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("song.json");
    let mut state = minimal_song();
    state.save_to_file(&path).unwrap();
    state.rename_song("Changed".to_owned()).unwrap();

    assert!(matches!(
      save_before_quit(&mut state, &path, |_| Ok(2)).unwrap(),
      QuitOutcome::Cancel
    ));
    assert!(state.has_unsaved_changes());
    assert_eq!(state.song_title(), "Changed");
    assert_eq!(
      AppState::load_from_file(&path).unwrap().song_title(),
      "Test song"
    );
  }

  #[test]
  fn failed_save_before_quit_preserves_changes_and_reports_error() {
    let directory = tempfile::tempdir().unwrap();
    let mut state = song_with_unsaved_changes();

    let QuitOutcome::SaveFailed(banner) =
      save_before_quit(&mut state, directory.path(), |_| Ok(0)).unwrap()
    else {
      panic!("failed save must prevent quitting");
    };
    assert!(banner.text.contains("Failure saving"));
    assert!(state.has_unsaved_changes());
    assert_eq!(state.song_title(), "Changed");
  }

  #[test]
  fn sequence_control_delete_requests_confirmation_without_removing_a_title() {
    let mut state = minimal_song();
    state.insert_new_pattern();
    let mut player = Player::default();
    let result = sequence_key(
      &mut state,
      &mut player,
      KeyEvent::new(KeyCode::Delete, KeyModifiers::CONTROL),
    );

    assert!(result.handled);
    assert!(result.delete_pattern);
    assert_eq!(state.sequence().titles.len(), 2);
    assert_eq!(state.patterns().len(), 2);
  }

  fn song_with_repeated_pattern_and_player() -> (AppState, Player) {
    let mut state = minimal_song();
    state.test_pattern_defaults_mut().num_rows = std::num::NonZero::new(5).unwrap();
    state.insert_new_pattern();
    state.test_sequence_mut().duplicate_focused_title();
    state.focus.row_index = 4;
    let player = stopped_player_at_focus(&state, Instant::now());
    (state, player)
  }

  #[test]
  fn declined_or_failed_pattern_confirmation_preserves_song() {
    let (mut state, mut player) = song_with_repeated_pattern_and_player();

    let (sync, _) = confirm_and_delete_pattern(&mut state, &mut player, |title, references| {
      assert_eq!(title, "New pattern");
      assert_eq!(references, 2);
      Ok(false)
    })
    .unwrap();
    assert_eq!(sync, ViewportSync::None);
    assert_eq!(state.sequence().titles.len(), 3);
    assert!(
      confirm_and_delete_pattern(&mut state, &mut player, |_, _| anyhow::bail!(
        "input failed"
      ))
      .is_err()
    );
    assert_eq!(state.sequence().titles.len(), 3);
    assert_eq!(
      (player.state().sequence_index, player.state().row_index),
      (2, 4)
    );
  }

  #[test]
  fn confirmed_pattern_deletion_normalizes_stopped_player() {
    let (mut state, mut player) = song_with_repeated_pattern_and_player();
    let (sync, _) = confirm_and_delete_pattern(&mut state, &mut player, |_, _| Ok(true)).unwrap();
    assert_eq!(sync, ViewportSync::PatternAndSequence);
    assert_eq!(state.sequence().titles.len(), 1);
    assert_eq!(
      (player.state().sequence_index, player.state().row_index),
      (0, 0)
    );
  }

  fn history_with_second_pattern_focused() -> (AppState, Player) {
    let mut state = crate::state::test_state();
    state.insert_new_pattern();
    state.focus.row_index = state.get_current_pattern().num_rows.get() - 1;
    let mut player = Player::default();
    player.state_mut().sequence_index = 1;
    player.state_mut().row_index = state.focus.row_index;
    (state, player)
  }

  fn assert_history_clamped(
    state: &AppState,
    player: &Player,
    sequence_scroll: &ScrollViewState,
    pattern_scroll: &ScrollViewState,
  ) {
    assert_eq!(state.sequence().focus_index, 0);
    assert_eq!(state.focus.row_index, 0);
    assert_eq!(
      (player.state().sequence_index, player.state().row_index),
      (0, 0)
    );
    assert_eq!(sequence_scroll.offset().y, 0);
    assert_eq!(pattern_scroll.offset().y, 0);
  }

  #[test]
  fn undoing_pattern_insertion_synchronizes_focus_player_and_viewports() {
    let (mut state, mut player) = history_with_second_pattern_focused();
    let mut sequence_scroll = ScrollViewState::default();
    sequence_scroll.set_offset((0, 10).into());
    let mut pattern_scroll = ScrollViewState::default();
    pattern_scroll.set_offset((0, 50).into());

    assert!(
      traverse_history(
        HistoryDirection::Undo,
        &mut state,
        &mut player,
        &mut sequence_scroll,
        &mut pattern_scroll,
        (1, Size::new(40, 2)),
      )
      .unwrap()
    );
    assert_history_clamped(&state, &player, &sequence_scroll, &pattern_scroll);
  }

  #[test]
  fn redoing_pattern_deletion_synchronizes_focus_player_and_viewports() {
    let (mut state, mut player) = history_with_second_pattern_focused();
    state.delete_focused_pattern().unwrap();
    assert!(state.undo().unwrap());
    // Return focus and playback to the pattern that redo will remove.
    state.to_next_sequence_title();
    state.focus.row_index = state.get_current_pattern().num_rows.get() - 1;
    player.state_mut().sequence_index = 1;
    player.state_mut().row_index = state.focus.row_index;
    let mut sequence_scroll = ScrollViewState::default();
    sequence_scroll.set_offset((0, 10).into());
    let mut pattern_scroll = ScrollViewState::default();
    pattern_scroll.set_offset((0, 50).into());
    assert!(
      traverse_history(
        HistoryDirection::Redo,
        &mut state,
        &mut player,
        &mut sequence_scroll,
        &mut pattern_scroll,
        (1, Size::new(40, 2)),
      )
      .unwrap()
    );
    assert_history_clamped(&state, &player, &sequence_scroll, &pattern_scroll);
  }

  #[test]
  fn history_traversal_does_not_change_viewports_for_noops_or_nonstructural_edits() {
    let mut state = minimal_song();
    let mut player = Player::default();
    let mut sequence_scroll = ScrollViewState::default();
    let mut pattern_scroll = ScrollViewState::default();
    sequence_scroll.set_offset((0, 5).into());
    pattern_scroll.set_offset((0, 5).into());
    let sizes = (1, Size::new(40, 2));
    assert!(
      !traverse_history(
        HistoryDirection::Undo,
        &mut state,
        &mut player,
        &mut sequence_scroll,
        &mut pattern_scroll,
        sizes,
      )
      .unwrap()
    );
    state.rename_song("Edited".to_owned()).unwrap();
    assert!(
      traverse_history(
        HistoryDirection::Undo,
        &mut state,
        &mut player,
        &mut sequence_scroll,
        &mut pattern_scroll,
        sizes,
      )
      .unwrap()
    );
    assert_eq!(sequence_scroll.offset().y, 5);
    assert_eq!(pattern_scroll.offset().y, 5);
  }

  #[test]
  fn history_traversal_is_rejected_during_playback() {
    let mut state = minimal_song();
    state.rename_song("Edited".to_owned()).unwrap();
    assert!(state.undo().unwrap());
    let mut player = Player::default();
    let mut sequence_scroll = ScrollViewState::default();
    let mut pattern_scroll = ScrollViewState::default();
    player
      .start(&state, &mut SilentMidiSink, Instant::now())
      .unwrap();
    assert!(
      traverse_history(
        HistoryDirection::Redo,
        &mut state,
        &mut player,
        &mut sequence_scroll,
        &mut pattern_scroll,
        (1, Size::new(40, 2)),
      )
      .is_err()
    );
    assert_eq!(state.song_title(), "Test song");
    assert_eq!(state.redo_history().len(), 1);
  }

  #[test]
  fn history_traversal_follows_moved_sequence_entry() {
    let mut state = crate::state::test_state();
    state.insert_new_pattern();
    state.edit_focused_sequence(SequenceEdit::MoveUp).unwrap();
    state.focus.row_index = state.get_current_pattern().num_rows.get() - 1;
    let mut player = Player::default();
    player.state_mut().row_index = state.focus.row_index;
    let mut sequence_scroll = ScrollViewState::default();
    let mut pattern_scroll = ScrollViewState::default();
    pattern_scroll.set_offset((0, 50).into());

    assert!(
      traverse_history(
        HistoryDirection::Undo,
        &mut state,
        &mut player,
        &mut sequence_scroll,
        &mut pattern_scroll,
        (1, Size::new(40, 2)),
      )
      .unwrap()
    );
    assert_eq!(state.sequence().focus_index, 1);
    assert_eq!(state.focus.row_index, 15);
    assert_eq!(player.state().row_index, 0);
    assert_eq!(pattern_scroll.offset().y, 14);
  }

  #[test]
  fn history_slot_navigation_scrolls_to_original_occurrence_and_track() {
    let mut state = minimal_song();
    state.test_track_titles_mut().push("Bass".to_owned());
    state.insert_new_pattern();
    state
      .edit_focused_sequence(SequenceEdit::Duplicate)
      .unwrap();
    state.focus.row_index = 15;
    state.focus.track_index = 1;
    state.set_focused_note_effect(Some(Effect::Note(NoteEffect::Delay(
      TwoDigits::new(1).unwrap(),
    ))));
    *state.sequence_focus_mut() = 0;
    state.focus.row_index = 0;
    state.focus.track_index = 0;
    let mut player = Player::default();
    let mut sequence_scroll = ScrollViewState::default();
    let mut pattern_scroll = ScrollViewState::default();
    assert!(
      traverse_history(
        HistoryDirection::Undo,
        &mut state,
        &mut player,
        &mut sequence_scroll,
        &mut pattern_scroll,
        (1, Size::new(8, 2)),
      )
      .unwrap()
    );
    assert_eq!(
      (
        state.sequence().focus_index,
        state.focus.row_index,
        state.focus.track_index
      ),
      (2, 15, 1)
    );
    assert_eq!(sequence_scroll.offset().y, 2);
    assert!(pattern_scroll.offset().y <= 15 && pattern_scroll.offset().y + 2 > 15);
    assert!(pattern_scroll.offset().x > 0);
    assert_eq!(
      (player.state().sequence_index, player.state().row_index),
      (0, 0)
    );
  }

  #[test]
  fn failed_history_traversal_does_not_synchronize() {
    let mut state = minimal_song();
    state.insert_new_pattern();
    state.test_sequence_mut().loop_region = Some((0, 0));
    let mut player = Player::default();
    player.state_mut().sequence_index = 10;
    let mut sequence_scroll = ScrollViewState::default();
    let mut pattern_scroll = ScrollViewState::default();
    sequence_scroll.set_offset((0, 10).into());
    pattern_scroll.set_offset((0, 10).into());
    assert!(
      traverse_history(
        HistoryDirection::Undo,
        &mut state,
        &mut player,
        &mut sequence_scroll,
        &mut pattern_scroll,
        (1, Size::new(40, 2)),
      )
      .is_err()
    );
    assert_eq!(state.undo_history().len(), 1);
    assert_eq!(player.state().sequence_index, 10);
    assert_eq!(sequence_scroll.offset().y, 10);
    assert_eq!(pattern_scroll.offset().y, 10);
  }

  #[test]
  fn switching_to_sequence_records_automatic_loop_clear_only_when_needed() {
    let mut state = minimal_song();
    state
      .edit_focused_sequence(SequenceEdit::ExtendLoop)
      .unwrap();
    assert_eq!(state.sequence().loop_region, Some((0, 0)));
    edit_pattern_key(&mut state, KeyEvent::from(KeyCode::F(3)));
    assert_eq!(state.sequence().loop_region, None);
    assert_eq!(
      state.undo_history().last().unwrap().description(),
      "Clear loop"
    );
    let history_len = state.undo_history().len();
    edit_pattern_key(&mut state, KeyEvent::from(KeyCode::F(3)));
    assert_eq!(state.undo_history().len(), history_len);
    assert!(state.undo().unwrap());
    assert_eq!(state.sequence().loop_region, Some((0, 0)));
    assert!(state.redo().unwrap());
    assert_eq!(state.sequence().loop_region, None);
  }

  #[test]
  fn last_song_pattern_is_not_offered_for_deletion() {
    let mut state = minimal_song();
    let mut player = Player::default();
    let (_, banner) = confirm_and_delete_pattern(&mut state, &mut player, |_, _| {
      panic!("cannot delete the last song pattern")
    })
    .unwrap();
    assert!(banner.unwrap().text.contains("song empty"));
    assert_eq!(state.patterns().len(), 1);
  }

  #[test]
  fn deleting_sequence_entries_clamps_stopped_player_and_keeps_ui_renderable() {
    let mut state = minimal_song();
    for _ in 0..4 {
      state.test_sequence_mut().duplicate_focused_title();
    }
    state.test_sequence_mut().focus_index = 3;
    let now = Instant::now();
    let mut player = stopped_player_at_focus(&state, now);

    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    let mut sequence_scroll_state = ScrollViewState::default();
    let mut pattern_scroll_state = ScrollViewState::default();
    // The first deletion leaves index 3 valid; subsequent deletions clamp it.
    for expected_index in [3, 2, 1, 0] {
      let result = sequence_key(&mut state, &mut player, KeyEvent::from(KeyCode::Delete));
      assert!(result.handled);
      assert!(result.banner.is_none());
      assert_eq!(player.state().sequence_index, expected_index);
      terminal
        .draw(|frame| {
          draw_ui(
            frame,
            DrawState {
              app: &state,
              player: &player,
              mode: &UIMode::EditSequence,
            },
            &mut sequence_scroll_state,
            &mut pattern_scroll_state,
            None,
            None,
          );
        })
        .unwrap();
    }

    let result = sequence_key(&mut state, &mut player, KeyEvent::from(KeyCode::Delete));
    assert!(result.banner.is_some());
    assert_eq!(player.state().sequence_index, 0);
    player.start(&state, &mut SilentMidiSink, now).unwrap();
    assert_eq!(player.state().sequence_index, 0);
    assert_eq!(player.state().time, Duration::ZERO);
  }

  #[test]
  fn moving_song_end_clamps_stopped_player_sequence_and_row() {
    let mut state = minimal_song();
    state.test_pattern_defaults_mut().num_rows = std::num::NonZero::new(5).unwrap();
    state.insert_new_pattern();
    state.focus.row_index = 4;
    let now = Instant::now();
    let mut player = stopped_player_at_focus(&state, now);
    assert_eq!(
      (player.state().sequence_index, player.state().row_index),
      (1, 4)
    );

    // Moving the song end excludes the five-row pattern, leaving a one-row pattern.
    let result = sequence_key(
      &mut state,
      &mut player,
      KeyEvent::new(KeyCode::Down, KeyModifiers::CONTROL),
    );
    assert!(result.handled);
    assert!(result.banner.is_none());
    assert_eq!(state.sequence().end_of_song, 0);
    assert_eq!(player.state().sequence_index, 0);
    assert_eq!(player.state().row_index, 0);
    player.start(&state, &mut SilentMidiSink, now).unwrap();
    assert_eq!(player.state().sequence_index, 0);
    assert_eq!(player.state().row_index, 0);
  }

  #[test]
  fn playback_deadlines_are_processed_during_continuous_input() {
    let mut state = minimal_song();
    let mut note = crate::state::test_state().patterns()[0]
      .get_note(0, 0)
      .unwrap();
    note.effect = Some(Effect::Note(NoteEffect::Delay(TwoDigits::new(90).unwrap())));
    state.test_patterns_mut()[0].tracks.push(Track {
      notes: vec![Some(Slot::Note(note))],
    });
    let start = Instant::now();
    let mut player = Player::default();
    let mut midi = RecordingMidiSink(Vec::new());
    player.start(&state, &mut midi, start).unwrap();
    let mode = UIMode::Player {
      previous_mode: Box::new(UIMode::EditPattern),
    };

    for (before, after, expected_timeout, expected_tick) in [
      (0, 60_000, 100_000, false),
      (60_000, 112_499, 52_500, false),
      (112_499, 112_500, 1, true),
      (112_500, 125_000, 12_500, true),
    ] {
      let mut times = [
        start + Duration::from_micros(before),
        start + Duration::from_micros(after),
      ]
      .into_iter();
      let (input_ready, ticked) = poll_and_process_playback(
        &mode,
        &state,
        &mut player,
        &mut midi,
        || times.next().unwrap(),
        |timeout| {
          assert_eq!(timeout, Duration::from_micros(expected_timeout));
          Ok(true)
        },
      )
      .unwrap();
      assert!(input_ready);
      assert_eq!(ticked, expected_tick);
    }

    assert_eq!(
      midi.0,
      vec![vec![MIDI_PROGRAM_CHANGE, 0], vec![MIDI_NOTE_ON, 36, 64]]
    );
    assert_eq!(player.state().time, Duration::ZERO);
  }

  #[test]
  fn poll_timeout_processes_playback_and_edit_mode_does_not_tick() {
    let state = crate::state::test_state();
    let start = Instant::now();
    let mut player = Player::default();
    let mut midi = RecordingMidiSink(Vec::new());
    player.start(&state, &mut midi, start).unwrap();
    let mode = UIMode::Player {
      previous_mode: Box::new(UIMode::EditPattern),
    };
    let deadline = player.next_deadline().unwrap();
    let mut times = [start, deadline].into_iter();
    let result = poll_and_process_playback(
      &mode,
      &state,
      &mut player,
      &mut midi,
      || times.next().unwrap(),
      |_| Ok(false),
    )
    .unwrap();
    assert_eq!(result, (false, true));

    let messages = midi.0.clone();
    let result = poll_and_process_playback(
      &UIMode::EditPattern,
      &state,
      &mut player,
      &mut midi,
      || panic!("edit mode does not need the clock"),
      |timeout| {
        assert_eq!(timeout, MAX_EVENT_POLL_TIMEOUT);
        Ok(true)
      },
    )
    .unwrap();
    assert_eq!(result, (true, false));
    assert_eq!(midi.0, messages);
  }

  #[test]
  fn test_song_loads_from_file() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/test.json");
    let state = AppState::load_from_file(&path).unwrap();

    assert_eq!(state.sequence().end_of_song, 7);
    assert_eq!(state.get_current_pattern().title, "Intro B");
  }

  #[test]
  fn note_key_to_pitch_maps_requested_layout() {
    for (pitch, ch) in "awsedftgyhujkolp".chars().enumerate() {
      assert_eq!(
        note_key_to_pitch(ch),
        Some((Semitone((pitch % 12) as u8), (pitch / 12) as i16))
      );
    }
    assert_eq!(note_key_to_pitch('b'), None);
  }

  #[test]
  fn note_entry_transposes_keys_without_changing_editor_octave() {
    for (ch, modifiers, base, expected_octave, semitone) in [
      ('k', KeyModifiers::NONE, 3, 4, 0),
      ('o', KeyModifiers::NONE, 3, 4, 1),
      ('l', KeyModifiers::NONE, 3, 4, 2),
      ('p', KeyModifiers::NONE, 3, 4, 3),
      ('P', KeyModifiers::SHIFT, 3, 5, 3),
      ('P', KeyModifiers::ALT | KeyModifiers::SHIFT, 3, 3, 3),
      ('a', KeyModifiers::SHIFT, 3, 4, 0),
      ('A', KeyModifiers::NONE, 3, 4, 0),
      ('K', KeyModifiers::SHIFT, 3, 5, 0),
      ('a', KeyModifiers::ALT | KeyModifiers::SHIFT, 3, 2, 0),
      ('A', KeyModifiers::ALT, 3, 2, 0),
      ('K', KeyModifiers::ALT | KeyModifiers::SHIFT, 3, 3, 0),
      ('a', KeyModifiers::ALT | KeyModifiers::SHIFT, 0, 0, 0),
      ('k', KeyModifiers::ALT | KeyModifiers::SHIFT, 0, 0, 0),
      (
        'k',
        KeyModifiers::NONE,
        Note::MAX_OCTAVE,
        Note::MAX_OCTAVE,
        0,
      ),
      (
        'K',
        KeyModifiers::ALT | KeyModifiers::SHIFT,
        Note::MAX_OCTAVE,
        Note::MAX_OCTAVE,
        0,
      ),
      (
        'A',
        KeyModifiers::SHIFT,
        Note::MAX_OCTAVE,
        Note::MAX_OCTAVE,
        0,
      ),
    ] {
      let mut state = minimal_song();
      state.editor_settings.octave = Octave(base);
      let mut midi = RecordingMidiSink(Vec::new());
      let result = handle_edit_pattern_event(
        &mut state,
        &mut ScrollViewState::default(),
        &mut Player::default(),
        &mut midi,
        KeyEvent::new(KeyCode::Char(ch), modifiers),
      )
      .unwrap();
      assert!(result.handled, "{ch:?} {modifiers:?}");
      let note = state.get_current_pattern().get_note(0, 0).unwrap();
      assert_eq!(
        (note.octave, note.semitone),
        (Octave(expected_octave), Semitone(semitone))
      );
      assert_eq!(state.editor_settings.octave, Octave(base));
      assert_eq!(
        midi.0[1][..2],
        [MIDI_NOTE_ON, expected_octave * 12 + semitone]
      );
    }
  }

  #[test]
  fn note_entry_does_not_consume_alt_or_control_shortcuts() {
    for modifiers in [
      KeyModifiers::ALT,
      KeyModifiers::CONTROL,
      KeyModifiers::CONTROL | KeyModifiers::SHIFT,
      KeyModifiers::SUPER | KeyModifiers::SHIFT,
    ] {
      let mut state = minimal_song();
      let mut midi = RecordingMidiSink(Vec::new());
      let result = handle_edit_pattern_event(
        &mut state,
        &mut ScrollViewState::default(),
        &mut Player::default(),
        &mut midi,
        KeyEvent::new(KeyCode::Char('a'), modifiers),
      )
      .unwrap();
      assert!(!result.handled);
      assert!(state.get_current_pattern().get_note(0, 0).is_none());
      assert!(midi.0.is_empty());
    }
  }

  #[test]
  fn editor_setting_home_end_set_each_setting_to_its_bound() {
    let mut state = test_state();
    let max_instrument = state.instruments().max_index().unwrap();

    for setting in [
      EditorSettingFocus::Octave,
      EditorSettingFocus::Velocity,
      EditorSettingFocus::Step,
      EditorSettingFocus::Instrument,
    ] {
      handle_edit_settings_event(&mut state, KeyEvent::from(KeyCode::End), setting);
      match setting {
        EditorSettingFocus::Octave => assert_eq!(state.editor_settings.octave.0, Note::MAX_OCTAVE),
        EditorSettingFocus::Velocity => assert_eq!(state.editor_settings.velocity.0, 99),
        EditorSettingFocus::Step => assert_eq!(state.editor_settings.step, 16),
        EditorSettingFocus::Instrument => {
          assert_eq!(state.editor_settings.instrument, max_instrument);
        }
      }

      handle_edit_settings_event(&mut state, KeyEvent::from(KeyCode::Home), setting);
      match setting {
        EditorSettingFocus::Octave => assert_eq!(state.editor_settings.octave.0, 0),
        EditorSettingFocus::Velocity => assert_eq!(state.editor_settings.velocity.0, 0),
        EditorSettingFocus::Step => assert_eq!(state.editor_settings.step, 0),
        EditorSettingFocus::Instrument => {
          assert_eq!(state.editor_settings.instrument, InstrumentIndex(0));
        }
      }
    }
  }

  #[test]
  fn navigation_handlers_request_their_viewport_to_sync() {
    let mut state = test_state();
    let mut pattern_scroll_state = ScrollViewState::default();
    let mut player = Player::default();
    let mut midi = SilentMidiSink;
    let viewports = Viewports {
      sequence_height: 1,
      pattern_size: Size::new(1, 1),
    };

    let result = handle_edit_pattern_event(
      &mut state,
      &mut pattern_scroll_state,
      &mut player,
      &mut midi,
      KeyEvent::from(KeyCode::Down),
    )
    .unwrap();
    assert_eq!(result.viewport_sync, ViewportSync::Pattern);

    let result = handle_edit_sequence_event(&mut state, viewports, KeyEvent::from(KeyCode::Down));
    assert_eq!(result.viewport_sync, ViewportSync::Sequence);
  }

  #[test]
  fn shift_navigation_selects_inclusive_whole_tracks_in_both_directions() {
    let mut state = test_state();
    state.focus.row_index = 3;
    state.focus.track_index = 1;
    state.focus.track_column = TrackColumn::Velocity;
    select_with_key(&mut state, KeyCode::Down);
    let selection = state.pattern_selection().unwrap();
    assert_eq!(selection.rows(), 3..=4);
    assert_eq!(selection.tracks(), 1..=1);
    assert_eq!(
      selection.anchor,
      PatternPosition {
        row_index: 3,
        track_index: 1
      }
    );
    assert_eq!(
      selection.cursor,
      PatternPosition {
        row_index: 4,
        track_index: 1
      }
    );

    select_with_key(&mut state, KeyCode::Right);
    select_with_key(&mut state, KeyCode::Right);
    assert_eq!(state.pattern_selection().unwrap().tracks(), 1..=2);

    for _ in 0..3 {
      select_with_key(&mut state, KeyCode::Up);
    }
    select_with_key(&mut state, KeyCode::Home);
    let selection = state.pattern_selection().unwrap();
    assert_eq!(selection.rows(), 1..=3);
    assert_eq!(selection.tracks(), 0..=1);
    assert_eq!(
      selection.anchor,
      PatternPosition {
        row_index: 3,
        track_index: 1
      }
    );
  }

  #[test]
  fn pattern_selection_is_session_only_and_not_an_edit() {
    let mut state = test_state();
    let original = serde_json::to_value(&state).unwrap();
    select_with_key(&mut state, KeyCode::Down);

    assert!(!state.has_unsaved_changes());
    assert!(state.undo_history().is_empty());
    // Focus is serialized, but the session-only selection is not.
    let mut after = serde_json::to_value(&state).unwrap();
    after["focus"] = original["focus"].clone();
    assert_eq!(after, original);
    let loaded: AppState = serde_json::from_value(serde_json::to_value(&state).unwrap()).unwrap();
    assert!(loaded.pattern_selection().is_none());
  }

  #[test]
  fn shift_navigation_stays_within_the_current_sequence_entry() {
    let mut state = navigation_song();
    state.test_sequence_mut().focus_index = 2;
    for key in [KeyCode::Up, KeyCode::PageUp] {
      select_with_key(&mut state, key);
      assert_eq!(
        (state.sequence().focus_index, state.focus.row_index),
        (2, 0)
      );
    }
    for key in [KeyCode::PageDown, KeyCode::Down] {
      select_with_key(&mut state, key);
      assert_eq!(
        (state.sequence().focus_index, state.focus.row_index),
        (2, 1)
      );
    }
    edit_pattern_key(
      &mut state,
      KeyEvent::new(KeyCode::Home, KeyModifiers::CONTROL | KeyModifiers::SHIFT),
    );
    assert_eq!(
      (state.sequence().focus_index, state.focus.row_index),
      (2, 0)
    );
    edit_pattern_key(
      &mut state,
      KeyEvent::new(KeyCode::End, KeyModifiers::CONTROL | KeyModifiers::SHIFT),
    );
    assert_eq!(
      (state.sequence().focus_index, state.focus.row_index),
      (2, 1)
    );
    assert_eq!(state.pattern_selection().unwrap().rows(), 0..=1);

    edit_pattern_key(&mut state, KeyEvent::from(KeyCode::Down));
    assert_eq!(
      (state.sequence().focus_index, state.focus.row_index),
      (3, 0)
    );
    assert!(state.pattern_selection().is_none());
  }

  #[test]
  fn ordinary_navigation_and_shift_tab_clear_selection() {
    let mut state = test_state();
    state.focus.track_index = 2;
    state.focus.track_column = TrackColumn::Velocity;
    for key in [
      KeyEvent::from(KeyCode::Left),
      KeyEvent::from(KeyCode::PageDown),
      KeyEvent::from(KeyCode::Tab),
      KeyEvent::new(KeyCode::Tab, KeyModifiers::SHIFT),
      KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT),
    ] {
      select_with_key(&mut state, KeyCode::Down);
      assert!(state.pattern_selection().is_some());
      let before = state.focus.clone();
      edit_pattern_key(&mut state, key);
      assert!(state.pattern_selection().is_none(), "{key:?}");
      if key.modifiers == KeyModifiers::SHIFT {
        assert_eq!(
          state.focus.track_index,
          before.track_index.saturating_sub(1)
        );
      }
    }
  }

  #[test]
  fn escape_clears_pattern_selection_without_changing_the_document_or_cursor() {
    let mut state = test_state();
    select_with_key(&mut state, KeyCode::Down);
    assert!(state.pattern_selection().is_some());
    let document = serde_json::to_value(&state).unwrap();
    let mut harness = HistoryHarness::new(state, Player::default());

    for _ in 0..2 {
      let result = harness.dispatch_pattern(KeyEvent::from(KeyCode::Esc));
      assert!(result.handled);
      assert_eq!(result.new_mode, None);
      assert!(harness.state.pattern_selection().is_none());
      assert_eq!(serde_json::to_value(&harness.state).unwrap(), document);
      assert!(harness.state.undo_history().is_empty());
      assert!(harness.state.redo_history().is_empty());
      assert!(!harness.state.has_unsaved_changes());
    }

    let anchor = PatternPosition::from(&harness.state.focus);
    select_with_key(&mut harness.state, KeyCode::Down);
    assert_eq!(harness.state.pattern_selection().unwrap().anchor, anchor);
  }

  #[test]
  fn moving_focus_outside_pattern_navigation_invalidates_selection() {
    let mut state = test_state();
    select_with_key(&mut state, KeyCode::Down);
    let viewports = Viewports {
      sequence_height: 1,
      pattern_size: Size::new(1, 1),
    };
    handle_edit_sequence_event(&mut state, viewports, KeyEvent::from(KeyCode::Down));
    handle_edit_sequence_event(&mut state, viewports, KeyEvent::from(KeyCode::Up));
    assert!(state.pattern_selection().is_none());

    select_with_key(&mut state, KeyCode::Down);
    state.step_rows();
    assert!(state.pattern_selection().is_none());
  }

  #[test]
  fn insert_creates_pattern_from_pattern_panel() {
    let mut state = test_state();
    let initial_pattern_count = state.patterns().len();
    let mut pattern_scroll_state = ScrollViewState::default();
    let result = handle_edit_pattern_event(
      &mut state,
      &mut pattern_scroll_state,
      &mut Player::default(),
      &mut SilentMidiSink,
      KeyEvent::new(KeyCode::Insert, KeyModifiers::CONTROL),
    )
    .unwrap();

    assert!(result.handled);
    assert_eq!(result.viewport_sync, ViewportSync::PatternAndSequence);
    assert_eq!(state.patterns().len(), initial_pattern_count + 1);
    assert_eq!(state.get_current_pattern().title, "New pattern");
  }

  #[test]
  fn pattern_panel_smoke_test() {
    let mut state = minimal_song();
    let mut pattern_scroll_state = ScrollViewState::default();
    let mut player = Player::default();
    let mut midi = SilentMidiSink;

    for key in [
      KeyEvent::from(KeyCode::Up),
      KeyEvent::from(KeyCode::Down),
      KeyEvent::from(KeyCode::Left),
      KeyEvent::from(KeyCode::Right),
      KeyEvent::new(KeyCode::Up, KeyModifiers::CONTROL),
      KeyEvent::new(KeyCode::Down, KeyModifiers::CONTROL),
      KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL),
      KeyEvent::new(KeyCode::Right, KeyModifiers::CONTROL),
      KeyEvent::from(KeyCode::Tab),
      KeyEvent::new(KeyCode::Tab, KeyModifiers::SHIFT),
      KeyEvent::from(KeyCode::PageUp),
      KeyEvent::from(KeyCode::PageDown),
      KeyEvent::from(KeyCode::Home),
      KeyEvent::from(KeyCode::End),
      KeyEvent::new(KeyCode::Home, KeyModifiers::CONTROL),
      KeyEvent::new(KeyCode::End, KeyModifiers::CONTROL),
      KeyEvent::from(KeyCode::F(2)),
      KeyEvent::from(KeyCode::F(3)),
      KeyEvent::new(KeyCode::Insert, KeyModifiers::CONTROL),
      KeyEvent::from(KeyCode::Delete),
      KeyEvent::from(KeyCode::Enter),
      KeyEvent::from(KeyCode::Char('z')),
      KeyEvent::from(KeyCode::Char('x')),
      KeyEvent::from(KeyCode::Char('c')),
      KeyEvent::from(KeyCode::Char('v')),
      KeyEvent::from(KeyCode::Char('a')),
      KeyEvent::from(KeyCode::Char('w')),
      KeyEvent::from(KeyCode::Char('s')),
      KeyEvent::from(KeyCode::Char('e')),
      KeyEvent::from(KeyCode::Char('d')),
      KeyEvent::from(KeyCode::Char('f')),
      KeyEvent::from(KeyCode::Char('t')),
      KeyEvent::from(KeyCode::Char('g')),
      KeyEvent::from(KeyCode::Char('y')),
      KeyEvent::from(KeyCode::Char('h')),
      KeyEvent::from(KeyCode::Char('u')),
      KeyEvent::from(KeyCode::Char('j')),
    ] {
      let result = handle_edit_pattern_event(
        &mut state,
        &mut pattern_scroll_state,
        &mut player,
        &mut midi,
        key,
      )
      .unwrap();
      assert!(result.handled, "pattern key {key:?} was not handled");
    }

    for column in [TrackColumn::Instrument, TrackColumn::Velocity] {
      state.focus.track_column = column;
      for digit in '0'..='9' {
        let result = handle_edit_pattern_event(
          &mut state,
          &mut pattern_scroll_state,
          &mut player,
          &mut midi,
          KeyEvent::from(KeyCode::Char(digit)),
        )
        .unwrap();
        assert!(result.handled, "{column:?} digit {digit:?} was not handled");
      }
    }
  }

  #[test]
  fn pattern_element_smoke_test() {
    let mut state = minimal_song();

    for key in [
      KeyEvent::from(KeyCode::Up),
      KeyEvent::from(KeyCode::Down),
      KeyEvent::from(KeyCode::PageUp),
      KeyEvent::from(KeyCode::PageDown),
      KeyEvent::from(KeyCode::Home),
      KeyEvent::from(KeyCode::End),
      KeyEvent::new(KeyCode::Enter, KeyModifiers::CONTROL),
      KeyEvent::from(KeyCode::Enter),
      KeyEvent::from(KeyCode::Esc),
    ] {
      let result = handle_edit_pattern_element_event(&mut state, key).unwrap();
      assert!(
        result.handled,
        "pattern element key {key:?} was not handled"
      );
    }
  }

  #[test]
  fn sequence_panel_smoke_test() {
    let mut state = minimal_song();
    let viewports = Viewports {
      sequence_height: 1,
      pattern_size: Size::new(1, 1),
    };

    for key in [
      KeyEvent::from(KeyCode::Up),
      KeyEvent::from(KeyCode::Down),
      KeyEvent::from(KeyCode::PageUp),
      KeyEvent::from(KeyCode::PageDown),
      KeyEvent::from(KeyCode::Home),
      KeyEvent::from(KeyCode::End),
      KeyEvent::new(KeyCode::Up, KeyModifiers::CONTROL),
      KeyEvent::new(KeyCode::Down, KeyModifiers::CONTROL),
      KeyEvent::from(KeyCode::F(2)),
      KeyEvent::from(KeyCode::Char('d')),
      KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL),
      KeyEvent::new(KeyCode::Insert, KeyModifiers::CONTROL),
      KeyEvent::from(KeyCode::Delete),
      KeyEvent::from(KeyCode::F(4)),
      KeyEvent::from(KeyCode::Enter),
    ] {
      let result = handle_edit_sequence_event(&mut state, viewports, key);
      assert!(result.handled, "sequence key {key:?} was not handled");
    }
  }

  fn assert_pattern_key_scrolls_sequence(
    key: KeyEvent,
    (start_index, start_row, start_offset): (usize, usize, u16),
    (expected_index, expected_offset): (usize, u16),
  ) {
    let mut player = Player::default();
    let viewports = Viewports {
      sequence_height: 2,
      pattern_size: Size::new(40, 2),
    };

    let mut state = minimal_song();
    state.test_patterns_mut()[0].num_rows = std::num::NonZero::new(2).unwrap();
    for _ in 0..4 {
      state.test_sequence_mut().duplicate_focused_title();
    }
    // The end marker follows title 1, so pool titles appear one row after their index.
    state.test_sequence_mut().end_of_song = 1;
    state.test_sequence_mut().focus_index = start_index;
    state.focus.row_index = start_row;
    let mut sequence_scroll_state = ScrollViewState::default();
    sequence_scroll_state.set_offset((0, start_offset).into());
    let mut pattern_scroll_state = ScrollViewState::default();
    let result = handle_edit_pattern_event(
      &mut state,
      &mut pattern_scroll_state,
      &mut player,
      &mut SilentMidiSink,
      key,
    )
    .unwrap();
    assert_eq!(state.sequence().focus_index, expected_index, "{key:?}");
    sync_viewport(
      result.viewport_sync,
      &mut state,
      &player,
      &mut sequence_scroll_state,
      &mut pattern_scroll_state,
      viewports,
    );
    assert_eq!(sequence_scroll_state.offset().y, expected_offset, "{key:?}");
  }

  #[test]
  fn pattern_row_and_page_navigation_scroll_sequence_across_boundaries() {
    for key in [KeyCode::Up, KeyCode::PageUp] {
      assert_pattern_key_scrolls_sequence(key.into(), (3, 0, 4), (2, 3));
    }
    for key in [KeyCode::Down, KeyCode::PageDown] {
      assert_pattern_key_scrolls_sequence(key.into(), (1, 1, 0), (2, 2));
    }
  }

  #[test]
  fn pattern_endpoint_navigation_scrolls_sequence_to_song_and_pool_ends() {
    assert_pattern_key_scrolls_sequence(
      KeyEvent::new(KeyCode::Home, KeyModifiers::CONTROL),
      (3, 1, 4),
      (0, 0),
    );
    assert_pattern_key_scrolls_sequence(
      KeyEvent::new(KeyCode::End, KeyModifiers::CONTROL),
      (0, 0, 0),
      (1, 1),
    );
    assert_pattern_key_scrolls_sequence(
      KeyEvent::new(KeyCode::End, KeyModifiers::CONTROL),
      (1, 1, 0),
      (4, 4),
    );
  }

  #[test]
  fn editor_settings_smoke_test() {
    let mut state = minimal_song();
    for key in [
      KeyEvent::from(KeyCode::Up),
      KeyEvent::from(KeyCode::Down),
      KeyEvent::from(KeyCode::PageUp),
      KeyEvent::from(KeyCode::PageDown),
      KeyEvent::from(KeyCode::Left),
      KeyEvent::from(KeyCode::Right),
      KeyEvent::from(KeyCode::Home),
      KeyEvent::from(KeyCode::End),
      KeyEvent::from(KeyCode::Char('z')),
      KeyEvent::from(KeyCode::Char('x')),
      KeyEvent::from(KeyCode::Char('c')),
      KeyEvent::from(KeyCode::Char('v')),
      KeyEvent::from(KeyCode::Enter),
      KeyEvent::from(KeyCode::Esc),
    ] {
      let result = handle_edit_settings_event(&mut state, key, EditorSettingFocus::Octave);
      assert!(result.handled, "editor setting key {key:?} was not handled");
    }
  }

  #[test]
  fn rendering_smoke_test() {
    let state = minimal_song();
    let mut sequence_scroll_state = ScrollViewState::default();
    let mut pattern_scroll_state = ScrollViewState::default();
    let player = Player::default();
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
      .draw(|frame| {
        draw_ui(
          frame,
          DrawState {
            app: &state,
            player: &player,
            mode: &UIMode::EditPattern,
          },
          &mut sequence_scroll_state,
          &mut pattern_scroll_state,
          None,
          None,
        );
      })
      .unwrap();
  }

  struct CursorRenderTest {
    state: AppState,
    player: Player,
    terminal: Terminal<TestBackend>,
    sequence_scroll: ScrollViewState,
    pattern_scroll: ScrollViewState,
  }

  impl CursorRenderTest {
    fn new() -> Self {
      let mut state = minimal_song();
      state.test_patterns_mut()[0].num_rows = std::num::NonZero::new(12).unwrap();
      state.focus.row_index = 4;
      Self {
        state,
        player: Player::default(),
        terminal: Terminal::new(TestBackend::new(80, 24)).unwrap(),
        sequence_scroll: ScrollViewState::default(),
        pattern_scroll: ScrollViewState::default(),
      }
    }

    fn render(
      &mut self,
      mode: &UIMode,
      dialog: Option<&InputDialog<AppState>>,
    ) -> Option<ratatui::layout::Position> {
      use ratatui::style::Modifier;

      draw_with_cursor(&mut self.terminal, |frame| {
        let (_, _, cursor) = draw_ui(
          frame,
          DrawState {
            app: &self.state,
            player: &self.player,
            mode,
          },
          &mut self.sequence_scroll,
          &mut self.pattern_scroll,
          None,
          dialog,
        );
        cursor
      })
      .unwrap();
      assert!(!self.terminal.backend().cursor_visible());
      let buffer = self.terminal.backend().buffer();
      let mut cursor_cells = buffer
        .area
        .positions()
        .filter(|&position| buffer[position].modifier.contains(Modifier::REVERSED));
      let cursor = cursor_cells.next();
      assert_eq!(cursor_cells.next(), None);
      cursor
    }
  }

  #[test]
  fn cursor_remains_steady_and_follows_pattern_navigation() {
    let mut ui = CursorRenderTest::new();
    let before = ui.render(&UIMode::EditPattern, None).unwrap();
    assert_eq!(ui.render(&UIMode::EditPattern, None), Some(before));
    edit_pattern_key(&mut ui.state, KeyCode::Up.into());
    let after = ui.render(&UIMode::EditPattern, None).unwrap();
    assert_eq!(after.x, before.x);
    assert_eq!(after.y + 1, before.y);
  }

  #[test]
  fn dialog_cursor_takes_precedence_over_pattern_cursor() {
    let mut ui = CursorRenderTest::new();
    let pattern_cursor = ui.render(&UIMode::EditPattern, None).unwrap();
    let dialog = pattern_title_dialog(&ui.state);
    let dialog_cursor = ui.render(&UIMode::EditPattern, Some(&dialog)).unwrap();
    assert_ne!(dialog_cursor, pattern_cursor);
    assert_eq!(ui.render(&UIMode::EditPattern, None), Some(pattern_cursor));
  }

  #[test]
  fn cursor_visibility_follows_active_mode() {
    let mut ui = CursorRenderTest::new();
    assert!(ui.render(&UIMode::EditSequence, None).is_none());
    assert!(
      ui.render(&UIMode::EditSetting(EditorSettingFocus::Octave), None)
        .is_some()
    );
  }

  #[test]
  fn horizontal_navigation_enters_virtual_tracks() {
    let mut state = test_state();
    let stored_tracks = state.get_current_pattern().tracks.len();
    state.test_track_titles_mut().push("Virtual".to_owned());
    state.focus.track_index = stored_tracks - 1;
    state.focus.track_column = TrackColumn::Note;
    let mut pattern_scroll_state = ScrollViewState::default();
    let mut player = Player::default();
    let mut midi = SilentMidiSink;

    handle_edit_pattern_event(
      &mut state,
      &mut pattern_scroll_state,
      &mut player,
      &mut midi,
      KeyEvent::from(KeyCode::Tab),
    )
    .unwrap();

    assert_eq!(state.focus.track_index, stored_tracks);
    assert_eq!(state.focus.track_column, TrackColumn::Note);

    state.focus.track_index = stored_tracks - 1;
    state.focus.track_column = TrackColumn::Effect;
    handle_edit_pattern_event(
      &mut state,
      &mut pattern_scroll_state,
      &mut player,
      &mut midi,
      KeyEvent::from(KeyCode::Right),
    )
    .unwrap();

    assert_eq!(state.focus.track_index, stored_tracks);
    assert_eq!(state.focus.track_column, TrackColumn::Note);
  }

  #[test]
  fn delete_removes_the_focused_note() {
    let mut state = test_state();
    let mut pattern_scroll_state = ScrollViewState::default();
    let mut player = Player::default();
    let mut midi = SilentMidiSink;
    let note = state.editor_settings.make_note(Semitone(0));
    state.set_focused_note(note);

    handle_edit_pattern_event(
      &mut state,
      &mut pattern_scroll_state,
      &mut player,
      &mut midi,
      KeyEvent::from(KeyCode::Delete),
    )
    .unwrap();

    let pattern = state.get_current_pattern();
    assert!(
      pattern
        .get_note(state.focus.row_index, state.focus.track_index)
        .is_none()
    );
  }

  #[test]
  fn effect_keys_edit_existing_notes_without_preview_or_stepping() {
    let mut state = crate::state::test_state();
    state.focus.track_column = TrackColumn::Effect;
    let original = state.get_current_pattern().get_note(0, 0).unwrap();
    let mut midi = RecordingMidiSink(Vec::new());
    let mut scroll = ScrollViewState::default();
    let mut player = Player::default();

    for (key, expected) in [
      ('T', tempo(0)),
      ('9', tempo(9)),
      ('9', tempo(99)),
      ('d', delay(0)),
      ('3', delay(3)),
      ('0', delay(30)),
      ('E', advance(0)),
      ('0', advance(0)),
      ('9', advance(9)),
      ('t', tempo(0)),
      ('D', delay(0)),
      ('e', advance(0)),
    ] {
      let result = handle_edit_pattern_event(
        &mut state,
        &mut scroll,
        &mut player,
        &mut midi,
        KeyEvent::from(KeyCode::Char(key)),
      )
      .unwrap();
      assert!(result.handled);
      let note = state.get_current_pattern().get_note(0, 0).unwrap();
      assert_eq!(note.effect, Some(expected));
      assert_eq!(note.octave, original.octave);
      assert_eq!(note.semitone, original.semitone);
      assert_eq!(note.instrument, original.instrument);
      assert_eq!(note.velocity, original.velocity);
      assert_eq!(state.focus.row_index, 0);
    }
    assert!(midi.0.is_empty());

    let result = handle_edit_pattern_event(
      &mut state,
      &mut scroll,
      &mut player,
      &mut midi,
      KeyEvent::from(KeyCode::Char('.')),
    )
    .unwrap();
    assert!(!result.handled);
    assert_eq!(
      state.get_current_pattern().get_note(0, 0).unwrap().effect,
      Some(advance(0))
    );
  }

  #[test]
  fn delete_in_effect_column_removes_only_the_effect() {
    for effect in example_effects() {
      let mut state = crate::state::test_state();
      state.focus.track_column = TrackColumn::Effect;
      state.set_focused_note_effect(Some(effect));
      let original = state.get_current_pattern().get_note(0, 0).unwrap();

      edit_pattern_key(&mut state, KeyEvent::from(KeyCode::Delete));
      let note = state.get_current_pattern().get_note(0, 0).unwrap();
      assert_eq!(note.effect, None);
      assert_eq!(note.octave, original.octave);
      assert_eq!(note.semitone, original.semitone);
      assert_eq!(note.instrument, original.instrument);
      assert_eq!(note.velocity, original.velocity);
      assert_eq!(state.focus.row_index, 0);

      edit_pattern_key(&mut state, KeyEvent::from(KeyCode::Char('4')));
      assert_eq!(
        state.get_current_pattern().get_note(0, 0).unwrap().effect,
        None
      );

      edit_pattern_key(&mut state, KeyEvent::from(KeyCode::Delete));
      assert!(state.get_current_pattern().get_note(0, 0).is_some());
    }
  }

  #[test]
  fn delete_note_preserves_only_song_effects_in_non_effect_columns() {
    for column in [
      TrackColumn::Note,
      TrackColumn::Instrument,
      TrackColumn::Velocity,
    ] {
      for effect in example_effects() {
        let mut state = crate::state::test_state();
        state.focus.track_column = column;
        state.set_focused_note_effect(Some(effect));
        edit_pattern_key(&mut state, KeyEvent::from(KeyCode::Delete));
        let expected = match effect {
          Effect::Song(_) => Some(Slot::OnlyEffect(effect)),
          Effect::Note(_) => None,
        };
        assert_eq!(state.get_current_pattern().get_slot(0, 0), expected);
      }
    }
  }

  fn selected_notes_fixture() -> AppState {
    let mut state = test_state();
    let mut note = state.get_current_pattern().get_note(0, 0).unwrap();
    note.effect = None;
    let effect = Effect::Note(NoteEffect::Delay(TwoDigits::new(37).unwrap()));
    for row in 0..=2 {
      for track in 0..=1 {
        state.focus.row_index = row;
        state.focus.track_index = track;
        state.clear_focused_slot();
      }
    }
    for (row, track) in [(0, 1), (2, 1), (3, 1), (0, 2)] {
      state.focus.row_index = row;
      state.focus.track_index = track;
      state.set_focused_note(note.clone());
    }
    // Include both notes and effect-only slots with each effect category.
    state.focus.row_index = 0;
    state.focus.track_index = 1;
    state.set_focused_note_effect(Some(effect));
    state.focus.row_index = 1;
    state.focus.track_index = 0;
    state.set_focused_note_effect(Some(effect));
    state.focus.row_index = 1;
    state.focus.track_index = 1;
    state.set_focused_note_effect(Some(tempo(22)));
    state.focus.row_index = 2;
    state.focus.track_index = 0;
    state.set_focused_note(note);
    state.set_focused_note_effect(Some(tempo(23)));

    // Select backwards with the cursor on an empty slot in the effect column.
    state.focus.row_index = 0;
    state.focus.track_index = 0;
    state.focus.track_column = TrackColumn::Effect;
    state.set_pattern_selection(PatternPosition {
      row_index: 2,
      track_index: 1,
    });
    state
  }

  fn assert_notes_outside_selection_unchanged(state: &AppState, original: &Pattern) {
    let pattern = state.get_current_pattern();
    assert_eq!(pattern.get_slot(3, 1), original.get_slot(3, 1));
    assert_eq!(pattern.get_slot(0, 2), original.get_slot(0, 2));
  }

  #[test]
  fn delete_selection_removes_note_effects_and_preserves_song_effects() {
    let mut state = selected_notes_fixture();
    let original = state.get_current_pattern().clone();
    let history_len = state.undo_history().len();

    edit_pattern_key(&mut state, KeyEvent::from(KeyCode::Delete));

    let pattern = state.get_current_pattern();
    assert_eq!(pattern.get_slot(0, 1), None);
    assert_eq!(pattern.get_slot(1, 0), None);
    assert_eq!(pattern.get_slot(2, 1), None);
    assert_eq!(pattern.get_slot(1, 1), Some(Slot::OnlyEffect(tempo(22))));
    assert_eq!(pattern.get_slot(2, 0), Some(Slot::OnlyEffect(tempo(23))));
    assert_notes_outside_selection_unchanged(&state, &original);
    assert!(state.pattern_selection().is_some());
    assert_eq!(state.undo_history().len(), history_len + 1);

    edit_pattern_key(&mut state, KeyEvent::from(KeyCode::Delete));
    assert_eq!(state.undo_history().len(), history_len + 1);
  }

  #[test]
  fn undo_and_redo_restore_selection_deletion_and_cursor() {
    let mut state = selected_notes_fixture();
    let selection = state.pattern_selection();
    let original = state.get_current_pattern().clone();
    edit_pattern_key(&mut state, KeyEvent::from(KeyCode::Delete));
    let deleted = state.get_current_pattern().clone();

    // The cursor is not a changed slot, but undo must still restore its position.
    state.focus.row_index = 3;
    state.focus.track_index = 1;
    assert!(state.undo().unwrap());
    assert_eq!(state.get_current_pattern(), &original);
    assert_eq!((state.focus.row_index, state.focus.track_index), (0, 0));
    assert_eq!(state.pattern_selection(), selection);
    state.clear_pattern_selection();
    assert!(state.redo().unwrap());
    assert_eq!(state.get_current_pattern(), &deleted);
    assert_eq!(state.pattern_selection(), selection);
  }

  #[test]
  fn history_restores_selection_before_note_entry_but_not_after_stepping() {
    let mut state = navigation_song();
    state.editor_settings.step = 1;
    state.set_pattern_selection(PatternPosition {
      row_index: 1,
      track_index: 0,
    });
    let selection = state.pattern_selection();
    let mut harness = HistoryHarness::new(state, Player::default());
    harness.dispatch_pattern(KeyEvent::from(KeyCode::Char('j')));
    assert!(harness.state.pattern_selection().is_none());
    harness.dispatch_pattern(undo_shortcut());
    assert_eq!(harness.state.pattern_selection(), selection);
    harness.dispatch_pattern(redo_shortcut());
    assert!(harness.state.pattern_selection().is_none());
  }

  #[test]
  fn history_restores_selection_before_f3_clears_it() {
    let mut state = navigation_song();
    state
      .edit_focused_sequence(SequenceEdit::ExtendLoop)
      .unwrap();
    state.set_pattern_selection(PatternPosition {
      row_index: 1,
      track_index: 0,
    });
    let selection = state.pattern_selection();
    let mut harness = HistoryHarness::new(state, Player::default());
    harness.dispatch_pattern(KeyEvent::from(KeyCode::F(3)));
    assert!(harness.state.pattern_selection().is_none());
    harness.dispatch_pattern(undo_shortcut());
    assert_eq!(harness.state.pattern_selection(), selection);
    harness.dispatch_pattern(redo_shortcut());
    assert!(harness.state.pattern_selection().is_none());
  }

  #[test]
  fn control_delete_clears_selection_as_one_undoable_edit() {
    let mut state = selected_notes_fixture();
    let original = state.get_current_pattern().clone();
    let history_len = state.undo_history().len();

    edit_pattern_key(
      &mut state,
      KeyEvent::new(KeyCode::Delete, KeyModifiers::CONTROL),
    );
    for row in 0..=2 {
      for track in 0..=1 {
        assert_eq!(state.get_current_pattern().get_slot(row, track), None);
      }
    }
    assert_notes_outside_selection_unchanged(&state, &original);
    assert!(state.pattern_selection().is_some());
    assert_eq!(state.undo_history().len(), history_len + 1);
    let cleared = state.get_current_pattern().clone();
    edit_pattern_key(
      &mut state,
      KeyEvent::new(KeyCode::Delete, KeyModifiers::CONTROL),
    );
    assert_eq!(state.undo_history().len(), history_len + 1);
    // Undo restores the original cursor even though its slot was already empty.
    state.focus.row_index = 3;
    state.focus.track_index = 1;
    assert!(state.undo().unwrap());
    assert_eq!(state.get_current_pattern(), &original);
    assert_eq!((state.focus.row_index, state.focus.track_index), (0, 0));
    assert!(state.redo().unwrap());
    assert_eq!(state.get_current_pattern(), &cleared);
  }

  #[test]
  fn replacing_a_note_preserves_each_effect() {
    for column in [
      TrackColumn::Note,
      TrackColumn::Instrument,
      TrackColumn::Velocity,
      TrackColumn::Effect,
    ] {
      for effect in example_effects() {
        let mut state = crate::state::test_state();
        state.focus.track_column = column;
        state.set_focused_note_effect(Some(effect));
        edit_pattern_key(&mut state, KeyEvent::from(KeyCode::Char('s')));
        let note = state.get_current_pattern().get_note(0, 0).unwrap();
        assert_eq!(note.semitone, Semitone(2));
        assert_eq!(note.effect, Some(effect));
      }
    }
  }

  #[test]
  fn effect_digits_do_not_create_notes() {
    let mut state = minimal_song();
    state.focus.track_column = TrackColumn::Effect;
    let mut midi = RecordingMidiSink(Vec::new());
    let mut scroll = ScrollViewState::default();
    let mut player = Player::default();
    for ch in ['1', '.'] {
      handle_edit_pattern_event(
        &mut state,
        &mut scroll,
        &mut player,
        &mut midi,
        KeyEvent::from(KeyCode::Char(ch)),
      )
      .unwrap();
    }
    assert!(state.get_current_pattern().get_note(0, 0).is_none());
    assert!(midi.0.is_empty());
    assert!(state.get_current_pattern().tracks.is_empty());

    handle_edit_pattern_event(
      &mut state,
      &mut scroll,
      &mut player,
      &mut midi,
      KeyEvent::from(KeyCode::Delete),
    )
    .unwrap();
    assert!(state.get_current_pattern().tracks.is_empty());
  }

  #[test]
  fn effect_keys_insert_effects_in_empty_cells() {
    for (ch, effect) in [
      ('t', tempo(0)),
      ('T', tempo(0)),
      ('d', delay(0)),
      ('D', delay(0)),
      ('e', advance(0)),
      ('E', advance(0)),
    ] {
      for (stored_track, virtual_track) in [(false, false), (true, false), (true, true)] {
        let mut state = minimal_song();
        state.test_patterns_mut()[0].num_rows = std::num::NonZeroUsize::new(4).unwrap();
        if stored_track {
          state.test_patterns_mut()[0]
            .tracks
            .push(Track { notes: vec![None] });
        }
        if virtual_track {
          state.test_track_titles_mut().push("Virtual".to_owned());
          state.focus.track_index = 1;
        }
        state.focus.track_column = TrackColumn::Effect;
        state.editor_settings.octave = Octave(3);
        state.editor_settings.velocity = Velocity(70);
        state.editor_settings.step = 2;
        let track_index = state.focus.track_index;
        let mut midi = RecordingMidiSink(Vec::new());

        let result = handle_edit_pattern_event(
          &mut state,
          &mut ScrollViewState::default(),
          &mut Player::default(),
          &mut midi,
          KeyEvent::from(KeyCode::Char(ch)),
        )
        .unwrap();

        assert!(result.handled);
        let slot = state
          .get_current_pattern()
          .get_slot(0, track_index)
          .unwrap();
        assert!(matches!(slot, Slot::OnlyEffect(_)));
        assert_eq!(slot.effect(), Some(effect));
        assert_eq!(state.focus.row_index, 0);
        assert_eq!(state.focus.track_column, TrackColumn::Effect);
        assert!(midi.0.is_empty());
      }
    }
  }

  #[test]
  fn effect_only_slot_can_be_edited_and_combined_with_a_note() {
    let mut state = minimal_song();
    state.focus.track_column = TrackColumn::Effect;
    let mut scroll = ScrollViewState::default();
    let mut midi = RecordingMidiSink(Vec::new());
    let mut player = Player::default();
    for ch in ['d', '3', '0'] {
      handle_edit_pattern_event(
        &mut state,
        &mut scroll,
        &mut player,
        &mut midi,
        KeyEvent::from(KeyCode::Char(ch)),
      )
      .unwrap();
    }
    assert_eq!(
      state.get_current_pattern().get_slot(0, 0).unwrap().effect(),
      Some(Effect::Note(NoteEffect::Delay(TwoDigits::new(30).unwrap())))
    );
    handle_edit_pattern_element_event(&mut state, KeyEvent::from(KeyCode::Up)).unwrap();
    assert_eq!(
      state.get_current_pattern().get_slot(0, 0).unwrap().effect(),
      Some(Effect::Note(NoteEffect::Delay(TwoDigits::new(31).unwrap())))
    );
    handle_edit_pattern_element_event(&mut state, KeyEvent::from(KeyCode::End)).unwrap();
    assert_eq!(
      state.get_current_pattern().get_slot(0, 0).unwrap().effect(),
      Some(Effect::Note(NoteEffect::Delay(TwoDigits::new(99).unwrap())))
    );
    state.focus.track_column = TrackColumn::Note;
    handle_edit_pattern_event(
      &mut state,
      &mut scroll,
      &mut player,
      &mut midi,
      KeyEvent::from(KeyCode::Char('a')),
    )
    .unwrap();
    assert_eq!(
      state.get_current_pattern().get_note(0, 0).unwrap().effect,
      Some(Effect::Note(NoteEffect::Delay(TwoDigits::new(99).unwrap())))
    );
    assert_eq!(midi.0.len(), 2);
  }

  #[test]
  fn changing_effect_kind_on_effect_only_slot_resets_digit_entry() {
    let mut state = minimal_song();
    state.focus.track_column = TrackColumn::Effect;
    let mut scroll = ScrollViewState::default();
    for ch in ['d', '5', 't', '3'] {
      handle_edit_pattern_event(
        &mut state,
        &mut scroll,
        &mut Player::default(),
        &mut SilentMidiSink,
        KeyEvent::from(KeyCode::Char(ch)),
      )
      .unwrap();
    }
    let slot = state.get_current_pattern().get_slot(0, 0).unwrap();
    assert!(matches!(slot, Slot::OnlyEffect(_)));
    assert_eq!(
      slot.effect(),
      Some(Effect::Song(SongEffect::SetTempo(
        TwoDigits::new(3).unwrap()
      )))
    );
  }

  #[test]
  fn delete_in_non_effect_columns_leaves_effect_only_slots_unchanged() {
    for column in [
      TrackColumn::Note,
      TrackColumn::Instrument,
      TrackColumn::Velocity,
    ] {
      for effect in example_effects() {
        let mut state = minimal_song();
        state.set_focused_note_effect(Some(effect));
        state.focus.track_column = column;
        edit_pattern_key(&mut state, KeyEvent::from(KeyCode::Delete));
        let slot = state.get_current_pattern().get_slot(0, 0).unwrap();
        assert!(matches!(slot, Slot::OnlyEffect(_)));
        assert_eq!(slot.effect(), Some(effect));
      }
    }
  }

  #[test]
  fn delete_in_effect_column_clears_effect_only_slot() {
    let mut state = minimal_song();
    state.set_focused_note_effect(Some(Effect::Note(NoteEffect::Delay(
      TwoDigits::new(20).unwrap(),
    ))));
    state.focus.track_column = TrackColumn::Effect;
    edit_pattern_key(&mut state, KeyEvent::from(KeyCode::Delete));
    assert!(state.get_current_pattern().get_slot(0, 0).is_none());
  }

  #[test]
  fn ctrl_delete_clears_entire_slot_from_any_column() {
    for column in [
      TrackColumn::Note,
      TrackColumn::Instrument,
      TrackColumn::Velocity,
      TrackColumn::Effect,
    ] {
      for has_note in [false, true] {
        let mut state = if has_note {
          crate::state::test_state()
        } else {
          minimal_song()
        };
        state.set_focused_note_effect(Some(Effect::Note(NoteEffect::Delay(
          TwoDigits::new(20).unwrap(),
        ))));
        state.focus.track_column = column;
        edit_pattern_key(
          &mut state,
          KeyEvent::new(KeyCode::Delete, KeyModifiers::CONTROL),
        );
        assert!(state.get_current_pattern().get_slot(0, 0).is_none());
      }
    }
  }

  #[test]
  fn inserting_a_note_emits_its_midi_note_on() {
    let mut state = test_state();
    let mut pattern_scroll_state = ScrollViewState::default();
    let mut player = Player::default();
    let mut midi = RecordingMidiSink(Vec::new());
    let row_index = state.focus.row_index;
    let track_index = state.focus.track_index;
    let note = state.editor_settings.make_note(Semitone(0));

    handle_edit_pattern_event(
      &mut state,
      &mut pattern_scroll_state,
      &mut player,
      &mut midi,
      KeyEvent::from(KeyCode::Char('a')),
    )
    .unwrap();

    assert_eq!(
      midi.0,
      vec![
        vec![MIDI_PROGRAM_CHANGE, note.instrument.0],
        vec![MIDI_NOTE_ON, 36, note.midi_velocity()],
      ]
    );
    let inserted_note = state
      .get_current_pattern()
      .get_note(row_index, track_index)
      .unwrap();
    assert_eq!(inserted_note.octave, note.octave);
    assert_eq!(inserted_note.semitone, note.semitone);
    assert_eq!(inserted_note.instrument, note.instrument);
    assert_eq!(inserted_note.velocity, note.velocity);
  }

  #[test]
  fn inserting_a_note_snaps_velocity_before_preview_and_storage() {
    let mut state = test_state();
    state.editor_settings.instrument = InstrumentIndex(2);
    state.editor_settings.velocity = Velocity(70);
    let mut midi = RecordingMidiSink(Vec::new());
    let row_index = state.focus.row_index;
    let track_index = state.focus.track_index;

    handle_edit_pattern_event(
      &mut state,
      &mut ScrollViewState::default(),
      &mut Player::default(),
      &mut midi,
      KeyEvent::from(KeyCode::Char('a')),
    )
    .unwrap();

    let note = state
      .get_current_pattern()
      .get_note(row_index, track_index)
      .unwrap();
    assert_eq!(note.velocity, Velocity(60));
    assert_eq!(state.editor_settings.velocity, Velocity(70));
    assert_eq!(
      midi.0,
      vec![
        vec![MIDI_PROGRAM_CHANGE, note.instrument.0],
        vec![MIDI_NOTE_ON, 36, note.midi_velocity()],
      ]
    );
  }

  #[test]
  fn inserting_custom_mapped_note_previews_resolved_pitch_and_warns_for_unmapped() {
    let mut state = minimal_song();
    *state.test_instruments_mut() = serde_json::from_value(serde_json::json!({
      "CustomMapped": [{
        "name": "Mapped",
        "velocity_boundaries": [],
        "auto_stop_note": false,
        "mappings": [
          {"input_min": 36, "input_max": 36, "target_instrument": 9, "output_start": 70}
        ]
      }]
    }))
    .unwrap();
    let mut midi = RecordingMidiSink(Vec::new());
    let mut scroll = ScrollViewState::default();
    let mut player = Player::default();

    handle_edit_pattern_event(
      &mut state,
      &mut scroll,
      &mut player,
      &mut midi,
      KeyEvent::from(KeyCode::Char('a')),
    )
    .unwrap();
    assert_eq!(midi.0[0], vec![MIDI_PROGRAM_CHANGE, 9]);
    assert_eq!(midi.0[1][..2], [MIDI_NOTE_ON, 70]);
    assert_eq!(
      state.get_current_pattern().get_note(0, 0).unwrap().semitone,
      Semitone(0)
    );

    handle_edit_pattern_event(
      &mut state,
      &mut scroll,
      &mut player,
      &mut midi,
      KeyEvent::from(KeyCode::Char('w')),
    )
    .unwrap();
    assert_player_warning(&mut player, "no mapping for pitch 37");
    assert!(take_player_banner(&mut player).is_none());
    assert_eq!(midi.0.len(), 2);
    assert_eq!(
      state.get_current_pattern().get_note(0, 0).unwrap().semitone,
      Semitone(1)
    );
  }

  #[test]
  fn playback_mapping_warnings_become_banners_on_start_tick_and_seek() {
    let mut state = navigation_song();
    *state.test_instruments_mut() = serde_json::from_value(serde_json::json!({
      "CustomMapped": [{
        "name": "Unmapped",
        "velocity_boundaries": [],
        "auto_stop_note": false,
        "mappings": []
      }]
    }))
    .unwrap();
    let mut player = Player::default();
    let mut midi = RecordingMidiSink(Vec::new());
    let now = Instant::now();
    player.start(&state, &mut midi, now).unwrap();
    assert_player_warning(&mut player, "no mapping for pitch 36");

    // The second row is due after 125 ms at the song's initial tempo.
    let mode = UIMode::Player {
      previous_mode: Box::new(UIMode::EditPattern),
    };
    assert_eq!(
      poll_and_process_playback(
        &mode,
        &state,
        &mut player,
        &mut midi,
        || now + Duration::from_millis(125),
        |_| Ok(false),
      )
      .unwrap(),
      (false, true)
    );
    assert_player_warning(&mut player, "pitch 37");

    player_key_event(
      &mut state,
      &mut player,
      &mut midi,
      KeyEvent::from(KeyCode::Home),
      Path::new("song.json"),
      now + Duration::from_millis(125),
    );
    assert_player_warning(&mut player, "pitch 36");
    assert!(midi.0.is_empty());
  }

  #[test]
  fn inserting_notes_auto_stops_the_previous_preview() {
    let mut state = minimal_song();
    *state.test_instruments_mut() = serde_json::from_value(serde_json::json!({
      "CustomMapped": [{
        "name": "Split",
        "velocity_boundaries": [],
        "auto_stop_note": true,
        "mappings": [
          {"input_min": 36, "input_max": 36, "target_instrument": 5, "output_start": 60},
          {"input_min": 37, "input_max": 37, "target_instrument": 7, "output_start": 72}
        ]
      }]
    }))
    .unwrap();
    let mut player = Player::default();
    let mut midi = RecordingMidiSink(Vec::new());
    let mut scroll = ScrollViewState::default();
    let velocity = state.editor_settings.make_note(Semitone(0)).midi_velocity();

    for key in ['a', 'w'] {
      handle_edit_pattern_event(
        &mut state,
        &mut scroll,
        &mut player,
        &mut midi,
        KeyEvent::from(KeyCode::Char(key)),
      )
      .unwrap();
    }

    assert_eq!(
      midi.0,
      vec![
        vec![MIDI_PROGRAM_CHANGE, 5],
        vec![MIDI_NOTE_ON, 60, velocity],
        vec![MIDI_NOTE_OFF, 60, 0],
        vec![MIDI_PROGRAM_CHANGE, 7],
        vec![MIDI_NOTE_ON, 72, velocity],
      ]
    );
  }

  #[test]
  fn pattern_element_velocity_keys_move_between_layers() {
    use crate::state::instruments::{InstrumentMetadata, InstrumentName, Instruments};

    let mut state = minimal_song();
    *state.test_instruments_mut() = Instruments::DirectMapped(vec![InstrumentMetadata {
      name: InstrumentName("Layered".to_owned()),
      state: Default::default(),
      velocity_boundaries: vec![0.2, 0.4, 0.8],
    }]);
    state.editor_settings.velocity = Velocity(80);
    state.set_focused_note(state.editor_settings.make_note(Semitone(0)));
    state.focus.track_column = TrackColumn::Velocity;

    for (key, expected) in [
      (KeyCode::Down, 60),
      (KeyCode::PageDown, 30),
      (KeyCode::Up, 60),
      (KeyCode::PageUp, 90),
    ] {
      handle_edit_pattern_element_event(&mut state, KeyEvent::from(key)).unwrap();
      assert_eq!(
        state.get_current_pattern().get_note(0, 0).unwrap().velocity,
        Velocity(expected)
      );
    }

    for digit in ['5', '5'] {
      handle_edit_pattern_event(
        &mut state,
        &mut ScrollViewState::default(),
        &mut Player::default(),
        &mut SilentMidiSink,
        KeyEvent::from(KeyCode::Char(digit)),
      )
      .unwrap();
    }
    assert_eq!(
      state.get_current_pattern().get_note(0, 0).unwrap().velocity,
      Velocity(55)
    );
    handle_edit_pattern_element_event(&mut state, KeyEvent::from(KeyCode::Up)).unwrap();
    assert_eq!(
      state.get_current_pattern().get_note(0, 0).unwrap().velocity,
      Velocity(60)
    );
  }

  #[test]
  fn pattern_element_keys_adjust_and_clamp_effects() {
    for constructor in [
      (|value| Effect::Song(SongEffect::SetTempo(value))) as fn(TwoDigits) -> Effect,
      |value| Effect::Note(NoteEffect::Delay(value)),
      |value| Effect::Note(NoteEffect::Advance(value)),
    ] {
      let mut state = crate::state::test_state();
      state.focus.track_column = TrackColumn::Effect;
      state.set_focused_note_effect(Some(constructor(TwoDigits::new(20).unwrap())));
      let original = state.get_current_pattern().get_note(0, 0).unwrap();

      for (key, value) in [
        (KeyCode::Up, 21),
        (KeyCode::Down, 20),
        (KeyCode::PageUp, 30),
        (KeyCode::PageDown, 20),
        (KeyCode::Home, 0),
        (KeyCode::Down, 0),
        (KeyCode::PageDown, 0),
        (KeyCode::End, 99),
        (KeyCode::Up, 99),
        (KeyCode::PageUp, 99),
        (KeyCode::PageDown, 89),
      ] {
        assert!(
          handle_edit_pattern_element_event(&mut state, KeyEvent::from(key))
            .unwrap()
            .handled
        );
        let note = state.get_current_pattern().get_note(0, 0).unwrap();
        assert_eq!(
          note.effect,
          Some(constructor(TwoDigits::new(value).unwrap()))
        );
        assert_eq!(note.octave, original.octave);
        assert_eq!(note.semitone, original.semitone);
        assert_eq!(note.instrument, original.instrument);
        assert_eq!(note.velocity, original.velocity);
      }
    }
  }

  #[test]
  fn pattern_element_effect_keys_leave_missing_effects_and_notes_unchanged() {
    let mut state = crate::state::test_state();
    state.focus.track_column = TrackColumn::Effect;
    state.set_focused_note_effect(None);
    for key in [
      KeyCode::Up,
      KeyCode::Down,
      KeyCode::PageUp,
      KeyCode::PageDown,
      KeyCode::Home,
      KeyCode::End,
    ] {
      handle_edit_pattern_element_event(&mut state, KeyEvent::from(key)).unwrap();
      assert_eq!(
        state.get_current_pattern().get_note(0, 0).unwrap().effect,
        None
      );
    }
    state.remove_focused_note();
    handle_edit_pattern_element_event(&mut state, KeyEvent::from(KeyCode::Up)).unwrap();
    assert!(state.get_current_pattern().get_note(0, 0).is_none());
  }

  #[test]
  fn inserting_a_note_works_from_any_column() {
    for track_column in [
      TrackColumn::Note,
      TrackColumn::Instrument,
      TrackColumn::Velocity,
      TrackColumn::Effect,
    ] {
      let mut state = test_state();
      state.focus.track_column = track_column;
      let row_index = state.focus.row_index;
      let track_index = state.focus.track_index;

      handle_edit_pattern_event(
        &mut state,
        &mut ScrollViewState::default(),
        &mut Player::default(),
        &mut SilentMidiSink,
        KeyEvent::from(KeyCode::Char('a')),
      )
      .unwrap();

      assert!(
        state
          .get_current_pattern()
          .get_note(row_index, track_index)
          .is_some(),
        "note was not inserted with {track_column:?} focused"
      );
    }
  }

  #[test]
  fn ctrl_enter_copies_focused_note_attributes_to_editor_settings() {
    let mut state = test_state();
    state.set_focused_note(Note {
      octave: Octave(5),
      semitone: Semitone(7),
      instrument: InstrumentIndex(2),
      velocity: Velocity(81),
      effect: None,
    });
    state.editor_settings.step = 9;

    let result = handle_edit_pattern_element_event(
      &mut state,
      KeyEvent::new(KeyCode::Enter, KeyModifiers::CONTROL),
    )
    .unwrap();

    assert!(result.handled);
    assert_eq!(result.new_mode, Some(UIMode::EditPattern));
    assert_eq!(state.editor_settings.octave, Octave(5));
    assert_eq!(state.editor_settings.velocity, Velocity(81));
    assert_eq!(state.editor_settings.instrument, InstrumentIndex(2));
    assert_eq!(state.editor_settings.step, 9);
  }

  #[test]
  fn ctrl_enter_copies_a_note_from_the_test_song() {
    let mut state = test_state();
    state.focus.row_index = 0;

    let result = handle_edit_pattern_element_event(
      &mut state,
      KeyEvent::new(KeyCode::Enter, KeyModifiers::CONTROL),
    )
    .unwrap();

    assert!(result.handled);
    assert_eq!(state.editor_settings.octave, Octave(3));
    assert_eq!(state.editor_settings.instrument, InstrumentIndex(2));
    assert_eq!(state.editor_settings.velocity, Velocity(20));
  }

  #[test]
  fn ctrl_enter_without_a_focused_note_leaves_editor_settings_unchanged() {
    let mut state = test_state();
    let initial_settings = state.editor_settings;

    let result = handle_edit_pattern_element_event(
      &mut state,
      KeyEvent::new(KeyCode::Enter, KeyModifiers::CONTROL),
    )
    .unwrap();

    assert!(result.handled);
    assert_eq!(result.new_mode, Some(UIMode::EditPattern));
    assert_eq!(state.editor_settings.octave, initial_settings.octave);
    assert_eq!(state.editor_settings.velocity, initial_settings.velocity);
    assert_eq!(
      state.editor_settings.instrument,
      initial_settings.instrument
    );
    assert_eq!(state.editor_settings.step, initial_settings.step);
  }

  #[test]
  fn dialog_and_player_modes_capture_global_shortcuts() {
    let mut state = test_state();
    let mut sequence_scroll_state = ScrollViewState::default();
    let mut pattern_scroll_state = ScrollViewState::default();
    let viewports = Viewports {
      sequence_height: 1,
      pattern_size: Size::new(1, 1),
    };
    let mut dialog = Some(pattern_title_dialog(&state));
    let mut player = Player::default();
    let mut midi = SilentMidiSink;
    let quit = Event::Key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL));

    let result = {
      let mut context = EventContext {
        sequence_scroll_state: &mut sequence_scroll_state,
        pattern_scroll_state: &mut pattern_scroll_state,
        viewports,
        optional_dialog: &mut dialog,
        song_file_path: Path::new("test.json"),
        player: &mut player,
        midi: &mut midi,
        clipboard: &mut TestClipboard::default(),
        now: Instant::now(),
        show_history: false,
      };
      handle_event(&UIMode::EditPattern, quit.clone(), &mut state, &mut context).unwrap()
    };
    assert!(!result.quit);

    dialog = None;
    let result = {
      let mut context = EventContext {
        sequence_scroll_state: &mut sequence_scroll_state,
        pattern_scroll_state: &mut pattern_scroll_state,
        viewports,
        optional_dialog: &mut dialog,
        song_file_path: Path::new("test.json"),
        player: &mut player,
        midi: &mut midi,
        clipboard: &mut TestClipboard::default(),
        now: Instant::now(),
        show_history: false,
      };
      handle_event(
        &UIMode::Player {
          previous_mode: Box::new(UIMode::EditPattern),
        },
        quit,
        &mut state,
        &mut context,
      )
      .unwrap()
    };
    assert!(result.quit);
  }

  struct HistoryHarness {
    state: AppState,
    player: Player,
    sequence_scroll: ScrollViewState,
    pattern_scroll: ScrollViewState,
    dialog: Option<InputDialog<AppState>>,
    clipboard: TestClipboard,
  }

  impl HistoryHarness {
    fn new(state: AppState, player: Player) -> Self {
      Self {
        state,
        player,
        sequence_scroll: ScrollViewState::default(),
        pattern_scroll: ScrollViewState::default(),
        dialog: None,
        clipboard: TestClipboard::default(),
      }
    }

    fn dispatch(&mut self, mode: &UIMode, key: KeyEvent) -> Result<(HandleEventResult, bool)> {
      let mut midi = SilentMidiSink;
      let mut context = EventContext {
        sequence_scroll_state: &mut self.sequence_scroll,
        pattern_scroll_state: &mut self.pattern_scroll,
        viewports: Viewports {
          sequence_height: 1,
          pattern_size: Size::new(40, 2),
        },
        optional_dialog: &mut self.dialog,
        song_file_path: Path::new("test.json"),
        player: &mut self.player,
        midi: &mut midi,
        clipboard: &mut self.clipboard,
        now: Instant::now(),
        show_history: false,
      };
      let result = handle_event(mode, Event::Key(key), &mut self.state, &mut context)?;
      Ok((result, context.show_history))
    }

    fn dispatch_list(
      &mut self,
      mode: &UIMode,
      key: KeyEvent,
      list: &mut InstrumentList,
      path: &Path,
    ) -> HandleEventResult {
      let mut midi = SilentMidiSink;
      let mut context = EventContext {
        sequence_scroll_state: &mut self.sequence_scroll,
        pattern_scroll_state: &mut self.pattern_scroll,
        viewports: Viewports {
          sequence_height: 1,
          pattern_size: Size::new(40, 2),
        },
        optional_dialog: &mut self.dialog,
        song_file_path: path,
        player: &mut self.player,
        midi: &mut midi,
        clipboard: &mut self.clipboard,
        now: Instant::now(),
        show_history: false,
      };
      handle_event_with_instruments(mode, Event::Key(key), &mut self.state, &mut context, list)
        .unwrap()
    }

    fn dispatch_element(&mut self, key: KeyCode) -> HandleEventResult {
      self
        .dispatch(&UIMode::EditPatternElement, KeyEvent::from(key))
        .unwrap()
        .0
    }

    fn dispatch_pattern(&mut self, key: KeyEvent) -> HandleEventResult {
      self.dispatch(&UIMode::EditPattern, key).unwrap().0
    }

    fn assert_empty_history_banner(&mut self, mode: &UIMode, key: KeyEvent, message: &str) {
      let undo = self.state.undo_history().to_vec();
      let redo = self.state.redo_history().to_vec();
      let (result, show) = self.dispatch(mode, key).unwrap();
      assert!(result.handled && !show);
      let banner = result.banner.expect("empty history must show a banner");
      assert_eq!(banner.text, message);
      assert_eq!(banner.style, INFO_BANNER_STYLE);
      assert_eq!(self.state.undo_history(), undo);
      assert_eq!(self.state.redo_history(), redo);
    }
  }

  #[test]
  fn instrument_list_routes_keys_and_preserves_editor_context() {
    use crate::state::instruments::InstrumentState;

    let mut harness = HistoryHarness::new(test_state(), Player::default());
    let mut list = InstrumentList::default();
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("song.json");
    let mode = UIMode::EditPattern;
    let original_focus = harness.state.focus.clone();
    let ctrl_m = KeyEvent::new(KeyCode::Char('m'), KeyModifiers::CONTROL);

    harness.dialog = Some(pattern_title_dialog(&harness.state));
    harness.dispatch_list(&mode, ctrl_m, &mut list, &path);
    assert!(!list.visible);
    harness.dialog = None;
    let enter = harness.dispatch_list(&mode, KeyCode::Enter.into(), &mut list, &path);
    assert_eq!(enter.new_mode, Some(UIMode::EditPatternElement));
    assert!(!list.visible);
    harness.dispatch_list(&mode, ctrl_m, &mut list, &path);
    assert!(list.visible);
    harness.dialog = Some(pattern_title_dialog(&harness.state));
    harness.dispatch_list(&mode, KeyCode::Char('m').into(), &mut list, &path);
    assert!(harness.dialog.as_ref().unwrap().input.ends_with('m'));
    assert_eq!(
      harness
        .state
        .instruments()
        .get(InstrumentIndex(0))
        .unwrap()
        .state,
      InstrumentState::On
    );
    harness.dispatch_list(&mode, KeyCode::Esc.into(), &mut list, &path);
    assert!(harness.dialog.is_none());
    assert!(list.visible);
    harness.dispatch_list(&mode, KeyCode::Char('m').into(), &mut list, &path);
    assert_eq!(
      harness
        .state
        .instruments()
        .get(InstrumentIndex(0))
        .unwrap()
        .state,
      InstrumentState::Mute
    );
    assert!(harness.state.has_unsaved_changes());
    harness.dispatch_list(&mode, KeyCode::Char('a').into(), &mut list, &path);
    assert_eq!(harness.state.focus, original_focus);
    harness.dispatch_list(&mode, undo_shortcut(), &mut list, &path);
    assert_eq!(
      harness
        .state
        .instruments()
        .get(InstrumentIndex(0))
        .unwrap()
        .state,
      InstrumentState::On
    );
    harness.dispatch_list(&mode, redo_shortcut(), &mut list, &path);
    harness.dispatch_list(
      &mode,
      KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL),
      &mut list,
      &path,
    );
    assert!(path.exists());
    assert!(!harness.state.has_unsaved_changes());
    assert!(
      harness
        .dispatch_list(
          &mode,
          KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL),
          &mut list,
          &path,
        )
        .quit
    );
    harness.dispatch_list(&mode, KeyCode::Esc.into(), &mut list, &path);
    assert!(!list.visible);
    assert_eq!(harness.state.focus, original_focus);
  }

  #[test]
  fn instrument_list_keeps_playback_running_and_blocks_history() {
    use crate::state::instruments::InstrumentState;

    let mut harness = HistoryHarness::new(test_state(), Player::default());
    let mut list = InstrumentList::default();
    let path = Path::new("unused.json");
    let editor = UIMode::EditSequence;
    harness.dispatch_list(
      &editor,
      KeyEvent::new(KeyCode::Char('m'), KeyModifiers::CONTROL),
      &mut list,
      path,
    );
    let mode = harness
      .dispatch_list(&editor, KeyCode::Char(' ').into(), &mut list, path)
      .new_mode
      .unwrap();
    assert!(matches!(mode, UIMode::Player { .. }));
    harness.dispatch_list(&mode, KeyCode::Char('s').into(), &mut list, path);
    harness.dispatch_list(&mode, undo_shortcut(), &mut list, path);
    assert_eq!(
      harness
        .state
        .instruments()
        .get(InstrumentIndex(0))
        .unwrap()
        .state,
      InstrumentState::Solo
    );
    let deadline = harness.player.next_deadline().unwrap();
    let (_, ticked) = poll_and_process_playback(
      &mode,
      &harness.state,
      &mut harness.player,
      &mut SilentMidiSink,
      || deadline,
      |_| Ok(false),
    )
    .unwrap();
    assert!(ticked);
    let result = harness.dispatch_list(&mode, KeyCode::Char(' ').into(), &mut list, path);
    assert_eq!(result.new_mode, Some(editor));
    assert!(list.visible);
    assert!(harness.player.next_deadline().is_none());
  }

  #[test]
  fn opening_instrument_list_ends_grouped_element_edit() {
    let mut harness = element_history_harness();
    let mode = UIMode::EditPatternElement;
    let mut list = InstrumentList::default();
    harness.dispatch_element(KeyCode::Up);
    assert_eq!(harness.state.undo_history().len(), 2);
    harness.dispatch_list(
      &mode,
      KeyEvent::new(KeyCode::Char('m'), KeyModifiers::CONTROL),
      &mut list,
      Path::new("unused.json"),
    );
    harness.dispatch_list(
      &mode,
      KeyCode::Esc.into(),
      &mut list,
      Path::new("unused.json"),
    );
    harness.dispatch_element(KeyCode::Up);
    assert_eq!(harness.state.undo_history().len(), 3);
  }

  #[test]
  fn instrument_overlay_clears_editor_and_handles_small_frames() {
    use ratatui::widgets::Paragraph;

    let state = minimal_song();
    let player = Player::default();
    let mut list = InstrumentList::default();
    for (width, height) in [(1, 1), (2, 2), (40, 8)] {
      let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
      terminal
        .draw(|frame| {
          draw_ui(
            frame,
            DrawState {
              app: &state,
              player: &player,
              mode: &UIMode::EditPattern,
            },
            &mut ScrollViewState::default(),
            &mut ScrollViewState::default(),
            None,
            None,
          );
          let area = frame.area();
          frame.render_widget(
            Paragraph::new("XXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXX"),
            ratatui::layout::Rect::new(
              area.x,
              area.y + area.height.saturating_sub(1),
              area.width,
              1,
            ),
          );
          list.draw(frame, &state);
        })
        .unwrap();
      if height == 8 {
        let buffer = terminal.backend().buffer();
        assert_eq!(buffer[(39, 7)].symbol(), " ");
      }
    }
  }

  fn undo_shortcut() -> KeyEvent {
    KeyEvent::new(KeyCode::Char('z'), KeyModifiers::CONTROL)
  }

  fn redo_shortcut() -> KeyEvent {
    KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL)
  }

  fn history_shortcuts() -> [KeyEvent; 3] {
    [
      undo_shortcut(),
      redo_shortcut(),
      KeyEvent::new(
        KeyCode::Char('Z'),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
      ),
    ]
  }

  fn clipboard_shortcut(ch: char, shift: bool) -> KeyEvent {
    let modifiers = if shift {
      KeyModifiers::CONTROL | KeyModifiers::SHIFT
    } else {
      KeyModifiers::CONTROL
    };
    KeyEvent::new(KeyCode::Char(ch), modifiers)
  }

  #[test]
  fn clipboard_shortcuts_copy_cut_and_undo_without_changing_modes() {
    let state = crate::state::test_state();
    let original = state.get_current_pattern().get_slot(0, 0);
    let mut harness = HistoryHarness::new(state, Player::default());
    let result = harness.dispatch_pattern(clipboard_shortcut('c', false));
    assert!(result.handled && result.banner.is_none() && result.new_mode.is_none());
    assert_eq!(harness.clipboard.writes, 1);
    assert!(harness.state.undo_history().is_empty());

    let result = harness.dispatch_pattern(clipboard_shortcut('x', false));
    assert!(result.handled && result.banner.is_none() && result.new_mode.is_none());
    assert_eq!(harness.state.get_current_pattern().get_slot(0, 0), None);
    assert_eq!(harness.state.undo_history().len(), 1);
    harness.dispatch_pattern(undo_shortcut());
    assert_eq!(harness.state.get_current_pattern().get_slot(0, 0), original);
  }

  fn clipboard_paste_harness() -> (HistoryHarness, Option<Slot>) {
    let mut state = navigation_song();
    // Copy an occupied slot followed by an empty one into a pattern with both slots occupied.
    state.focus.row_index = 1;
    state.clear_focused_slot();
    state.focus.row_index = 0;
    let source = state.get_current_pattern().get_slot(0, 0);
    let mut harness = HistoryHarness::new(state, Player::default());
    harness.dispatch_pattern(KeyEvent::new(KeyCode::Down, KeyModifiers::SHIFT));
    harness.dispatch_pattern(clipboard_shortcut('c', false));
    *harness.state.sequence_focus_mut() = 1;
    harness.state.focus.row_index = 0;
    harness.state.clear_pattern_selection();
    (harness, source)
  }

  fn assert_clipboard_paste(character: char, mix: bool) {
    let (mut harness, source) = clipboard_paste_harness();
    let before_first = harness.state.get_current_pattern().get_slot(0, 0);
    let before_second = harness.state.get_current_pattern().get_slot(1, 0);
    let history_len = harness.state.undo_history().len();
    let result = harness.dispatch_pattern(clipboard_shortcut(character, mix));
    assert!(result.handled && result.banner.is_none() && result.new_mode.is_none());
    assert_eq!(harness.state.get_current_pattern().get_slot(0, 0), source);
    assert_eq!(
      harness.state.get_current_pattern().get_slot(1, 0),
      if mix { before_second.clone() } else { None }
    );
    assert_eq!(harness.state.undo_history().len(), history_len + 1);
    harness.dispatch_pattern(undo_shortcut());
    assert_eq!(
      harness.state.get_current_pattern().get_slot(0, 0),
      before_first
    );
    assert_eq!(
      harness.state.get_current_pattern().get_slot(1, 0),
      before_second
    );
  }

  #[test]
  fn clipboard_paste_clears_destinations_for_empty_source_and_undoes_atomically() {
    assert_clipboard_paste('v', false);
  }

  #[test]
  fn clipboard_mix_paste_preserves_destinations_for_both_shifted_key_encodings() {
    for character in ['v', 'V'] {
      assert_clipboard_paste(character, true);
    }
  }

  #[test]
  fn clipboard_history_shortcuts_restore_cursor_without_banner() {
    for (character, mix) in [('x', false), ('v', false), ('V', true)] {
      let mut state = crate::state::test_state();
      state.test_patterns_mut()[0].num_rows = std::num::NonZero::new(2).unwrap();
      state.test_sequence_mut().duplicate_focused_title();
      let mut harness = HistoryHarness::new(state, Player::default());
      harness.dispatch_pattern(clipboard_shortcut('c', false));
      // Paste into an empty row; cut the copied note at its original row.
      if character != 'x' {
        harness.state.focus.row_index = 1;
      }
      let expected_row = harness.state.focus.row_index;
      assert!(
        harness
          .dispatch_pattern(clipboard_shortcut(character, mix))
          .banner
          .is_none()
      );
      for key in [undo_shortcut(), redo_shortcut()] {
        *harness.state.sequence_focus_mut() = 0;
        harness.state.focus.row_index = 0;
        let result = harness.dispatch_pattern(key);
        assert!(result.handled && result.banner.is_none());
        assert_eq!(
          (
            harness.state.sequence().focus_index,
            harness.state.focus.row_index
          ),
          (1, expected_row)
        );
      }
    }
  }

  #[test]
  fn clipboard_shortcuts_report_failures_without_editing() {
    let mut harness = HistoryHarness::new(crate::state::test_state(), Player::default());
    let before = harness.state.get_current_pattern().get_slot(0, 0);
    harness.clipboard.fail_write = true;
    for key in [
      clipboard_shortcut('c', false),
      clipboard_shortcut('x', false),
    ] {
      let result = harness.dispatch_pattern(key);
      let banner = result.banner.unwrap();
      assert_eq!(banner.style, ERROR_BANNER_STYLE);
      assert!(banner.text.contains("test write failure"));
    }
    harness.clipboard.fail_read = true;
    let result = harness.dispatch_pattern(clipboard_shortcut('v', false));
    assert!(result.banner.unwrap().text.contains("test read failure"));
    harness.clipboard.fail_read = false;
    harness.clipboard.text = "invalid".to_owned();
    let result = harness.dispatch_pattern(clipboard_shortcut('V', true));
    assert!(
      result
        .banner
        .unwrap()
        .text
        .contains("invalid pattern clipboard data")
    );
    assert_eq!(harness.state.get_current_pattern().get_slot(0, 0), before);
    assert!(harness.state.undo_history().is_empty());
  }

  #[test]
  fn clipboard_shortcuts_are_restricted_to_pattern_mode_and_dialogs_capture_them() {
    let keys = [
      clipboard_shortcut('c', false),
      clipboard_shortcut('x', false),
      clipboard_shortcut('v', false),
      clipboard_shortcut('V', true),
    ];
    let mut harness = HistoryHarness::new(test_state(), Player::default());
    harness.dialog = Some(pattern_title_dialog(&harness.state));
    for key in keys {
      harness.dispatch_pattern(key);
    }
    harness.dialog = None;
    for mode in [
      UIMode::EditPatternElement,
      UIMode::EditSequence,
      UIMode::EditSetting(EditorSettingFocus::Octave),
      UIMode::Player {
        previous_mode: Box::new(UIMode::EditPattern),
      },
    ] {
      for key in keys {
        harness.dispatch(&mode, key).unwrap();
      }
    }
    assert_eq!(harness.clipboard.reads, 0);
    assert_eq!(harness.clipboard.writes, 0);
    assert!(harness.state.undo_history().is_empty());
  }

  #[test]
  fn unmodified_setting_keys_still_switch_settings() {
    let mut harness = HistoryHarness::new(test_state(), Player::default());
    for (ch, setting) in [
      ('z', EditorSettingFocus::Octave),
      ('x', EditorSettingFocus::Velocity),
      ('c', EditorSettingFocus::Step),
      ('v', EditorSettingFocus::Instrument),
    ] {
      let result = harness.dispatch_pattern(KeyEvent::from(KeyCode::Char(ch)));
      assert_eq!(result.new_mode, Some(UIMode::EditSetting(setting)));
    }
    assert_eq!(harness.clipboard.reads, 0);
    assert_eq!(harness.clipboard.writes, 0);
  }

  fn harness_with_undo_and_redo() -> HistoryHarness {
    let mut state = song_with_unsaved_changes();
    state.rename_song("Another".to_owned()).unwrap();
    state.undo().unwrap();
    HistoryHarness::new(state, Player::default())
  }

  fn history_edit_modes() -> [UIMode; 4] {
    [
      UIMode::EditPattern,
      UIMode::EditPatternElement,
      UIMode::EditSequence,
      UIMode::EditSetting(EditorSettingFocus::Octave),
    ]
  }

  fn element_history_harness() -> HistoryHarness {
    let mut state = minimal_song();
    state.set_focused_note(state.editor_settings.make_note(Semitone(0)));
    state.focus.track_column = TrackColumn::Note;
    HistoryHarness::new(state, Player::default())
  }

  fn selected_test_slots(state: &AppState) -> [Option<Slot>; 2] {
    std::array::from_fn(|row| state.get_current_pattern().get_slot(row, 0))
  }

  fn assert_selected_element_key(reverse: bool, column: TrackColumn, key: KeyCode) {
    let mut state = navigation_song();
    state.focus.track_column = column;
    state.set_focused_note_effect(Some(tempo(20)));
    let mut expected = state.clone();
    // The existing single-slot operations are the oracle for each selected slot.
    for row in 0..2 {
      expected.focus.row_index = row;
      match key {
        KeyCode::Up => expected.adjust_focused_note(true, true),
        KeyCode::Down => expected.adjust_focused_note(false, true),
        KeyCode::PageUp => expected.adjust_focused_note(true, false),
        KeyCode::PageDown => expected.adjust_focused_note(false, false),
        KeyCode::Home => expected.set_focused_note_to_bound(false),
        KeyCode::End => expected.set_focused_note_to_bound(true),
        _ => unreachable!(),
      }
    }
    state.focus.row_index = usize::from(!reverse);
    state.set_pattern_selection(PatternPosition {
      row_index: usize::from(reverse),
      track_index: 0,
    });
    let selection = state.pattern_selection();
    let before = selected_test_slots(&state);
    let history_len = state.undo_history().len();
    let mut harness = HistoryHarness::new(state, Player::default());
    let enter = harness.dispatch_pattern(KeyEvent::from(KeyCode::Enter));
    assert_eq!(enter.new_mode, Some(UIMode::EditPatternElement));
    assert!(harness.dispatch_element(key).handled);
    assert_eq!(
      selected_test_slots(&harness.state),
      selected_test_slots(&expected),
      "{reverse:?} {column:?} {key:?}"
    );
    assert_eq!(harness.state.pattern_selection(), selection);
    assert_eq!(harness.state.focus.row_index, usize::from(!reverse));
    assert_eq!(
      harness.dispatch_element(KeyCode::Esc).new_mode,
      Some(UIMode::EditPattern)
    );
    assert_eq!(harness.state.pattern_selection(), selection);
    let changed = selected_test_slots(&harness.state) != before;
    assert_eq!(
      harness.state.undo_history().len(),
      history_len + usize::from(changed)
    );
    if changed {
      harness.dispatch_pattern(undo_shortcut());
      assert_eq!(selected_test_slots(&harness.state), before);
    }
  }

  #[test]
  fn selected_element_keys_apply_single_slot_rules_and_undo_atomically() {
    for reverse in [false, true] {
      for column in [
        TrackColumn::Note,
        TrackColumn::Instrument,
        TrackColumn::Velocity,
        TrackColumn::Effect,
      ] {
        for key in [
          KeyCode::Up,
          KeyCode::Down,
          KeyCode::PageUp,
          KeyCode::PageDown,
          KeyCode::Home,
          KeyCode::End,
        ] {
          assert_selected_element_key(reverse, column, key);
        }
      }
    }
  }

  #[test]
  fn selected_element_copy_uses_only_cursor_and_preserves_selection() {
    for empty_cursor in [false, true] {
      let mut state = navigation_song();
      state.focus.row_index = 1;
      if empty_cursor {
        state.clear_focused_slot();
      }
      state.focus.track_column = TrackColumn::Note;
      state.set_pattern_selection(PatternPosition {
        row_index: 0,
        track_index: 0,
      });
      let selected_note = state.get_current_pattern().get_note(1, 0);
      let initial = state.editor_settings;
      let selection = state.pattern_selection();
      let mut harness = HistoryHarness::new(state, Player::default());
      assert_eq!(
        harness
          .dispatch_pattern(KeyEvent::from(KeyCode::Enter))
          .new_mode,
        Some(UIMode::EditPatternElement)
      );
      let result = harness
        .dispatch(
          &UIMode::EditPatternElement,
          KeyEvent::new(KeyCode::Enter, KeyModifiers::CONTROL),
        )
        .unwrap()
        .0;
      assert_eq!(result.new_mode, Some(UIMode::EditPattern));
      let settings = harness.state.editor_settings;
      if let Some(note) = selected_note {
        assert_eq!(
          (settings.octave, settings.velocity, settings.instrument),
          (note.octave, note.velocity, note.instrument)
        );
      } else {
        assert_eq!(
          (settings.octave, settings.velocity, settings.instrument),
          (initial.octave, initial.velocity, initial.instrument)
        );
      }
      assert_eq!(settings.step, initial.step);
      assert_eq!(harness.state.pattern_selection(), selection);
      assert_eq!(harness.state.focus.row_index, 1);
    }
  }

  #[test]
  fn selected_element_edit_with_empty_cursor_groups_adjustments_and_redoes() {
    let mut state = navigation_song();
    state.focus.row_index = 1;
    state.clear_focused_slot();
    state.focus.track_column = TrackColumn::Note;
    state.set_pattern_selection(PatternPosition {
      row_index: 0,
      track_index: 0,
    });
    let selection = state.pattern_selection();
    let before = state.get_current_pattern().get_slot(0, 0);
    let history_len = state.undo_history().len();
    let mut harness = HistoryHarness::new(state, Player::default());
    assert_eq!(
      harness
        .dispatch_pattern(KeyEvent::from(KeyCode::Enter))
        .new_mode,
      Some(UIMode::EditPatternElement)
    );
    harness.dispatch_element(KeyCode::Up);
    harness.dispatch_element(KeyCode::Up);
    let after = harness.state.get_current_pattern().get_slot(0, 0);
    assert_ne!(before, after);
    assert_eq!(harness.state.get_current_pattern().get_slot(1, 0), None);
    assert_eq!(harness.state.undo_history().len(), history_len + 1);
    assert_eq!(
      harness.dispatch_element(KeyCode::Enter).new_mode,
      Some(UIMode::EditPattern)
    );
    assert_eq!(harness.state.pattern_selection(), selection);
    harness.dispatch_pattern(undo_shortcut());
    assert_eq!(harness.state.pattern_selection(), selection);
    assert_eq!(harness.state.get_current_pattern().get_slot(0, 0), before);
    harness.dispatch_pattern(redo_shortcut());
    assert_eq!(harness.state.pattern_selection(), selection);
    assert_eq!(harness.state.get_current_pattern().get_slot(0, 0), after);
    assert_eq!(harness.state.focus.row_index, 1);
  }

  #[test]
  fn selected_element_edits_respect_dialog_playback_and_history_shortcuts() {
    let mut state = navigation_song();
    state.focus.track_column = TrackColumn::Note;
    state.focus.row_index = 1;
    state.set_pattern_selection(PatternPosition {
      row_index: 0,
      track_index: 0,
    });
    let before = selected_test_slots(&state);
    let mut harness = HistoryHarness::new(state, Player::default());
    harness.dialog = Some(pattern_title_dialog(&harness.state));
    harness.dispatch_element(KeyCode::Up);
    harness.dialog = None;
    let player_mode = harness
      .dispatch_element(KeyCode::Char(' '))
      .new_mode
      .unwrap();
    harness
      .dispatch(&player_mode, KeyEvent::from(KeyCode::Up))
      .unwrap();
    harness
      .dispatch(&player_mode, KeyEvent::from(KeyCode::Char(' ')))
      .unwrap();
    assert_eq!(selected_test_slots(&harness.state), before);
    harness.dispatch_element(KeyCode::Up);
    harness
      .dispatch(&UIMode::EditPatternElement, undo_shortcut())
      .unwrap();
    assert_eq!(selected_test_slots(&harness.state), before);
  }

  #[test]
  fn element_adjustments_form_one_reversible_edit_per_session() {
    let mut harness = element_history_harness();
    let before = harness.state.get_current_pattern().get_slot(0, 0);

    for _ in 0..10 {
      harness.dispatch_element(KeyCode::Up);
    }
    let after = harness.state.get_current_pattern().get_slot(0, 0);
    assert_ne!(before, after);
    assert_eq!(harness.state.undo_history().len(), 2);
    assert_eq!(harness.state.undo_history()[1].events().count(), 1);
    harness.dispatch_element(KeyCode::Esc);
    harness
      .dispatch(&UIMode::EditPattern, undo_shortcut())
      .unwrap();
    assert_eq!(harness.state.get_current_pattern().get_slot(0, 0), before);
    harness
      .dispatch(&UIMode::EditPattern, redo_shortcut())
      .unwrap();
    assert_eq!(harness.state.get_current_pattern().get_slot(0, 0), after);

    harness.dispatch_element(KeyCode::Down);
    harness.dispatch_element(KeyCode::Enter);
    assert_eq!(harness.state.undo_history().len(), 3);
    harness
      .dispatch(&UIMode::EditPattern, undo_shortcut())
      .unwrap();
    assert_eq!(harness.state.get_current_pattern().get_slot(0, 0), after);
  }

  #[test]
  fn element_edit_group_handles_repeated_bound_keys() {
    let mut harness = element_history_harness();
    let before = harness.state.get_current_pattern().get_slot(0, 0);
    for key in [KeyCode::Up, KeyCode::Down, KeyCode::Home, KeyCode::Home] {
      harness.dispatch_element(key);
    }
    harness
      .dispatch(&UIMode::EditPatternElement, undo_shortcut())
      .unwrap();
    assert_eq!(harness.state.get_current_pattern().get_slot(0, 0), before);
    assert_eq!(harness.state.undo_history().len(), 1);
  }

  #[test]
  fn element_edit_group_omits_no_net_change_and_preserves_prior_history() {
    let mut harness = element_history_harness();
    for key in [KeyCode::Up, KeyCode::Down] {
      harness.dispatch_element(key);
    }
    assert_eq!(harness.state.undo_history().len(), 1);
    harness.dispatch_element(KeyCode::Up);
    assert_eq!(harness.state.undo_history().len(), 2);
  }

  #[test]
  fn element_edit_groups_end_on_undo_and_redo() {
    let mut harness = element_history_harness();
    harness.dispatch_element(KeyCode::Up);
    harness
      .dispatch(&UIMode::EditPatternElement, undo_shortcut())
      .unwrap();
    harness
      .dispatch(&UIMode::EditPatternElement, redo_shortcut())
      .unwrap();
    harness.dispatch_element(KeyCode::Up);
    assert_eq!(harness.state.undo_history().len(), 3);
  }

  #[test]
  fn element_edit_groups_end_on_save() {
    let mut harness = element_history_harness();
    harness.dispatch_element(KeyCode::Up);
    let directory = tempfile::tempdir().unwrap();
    harness
      .state
      .save_to_file(&directory.path().join("song.json"))
      .unwrap();
    harness.dispatch_element(KeyCode::Up);
    assert_eq!(harness.state.undo_history().len(), 3);
  }

  #[test]
  fn element_edit_groups_end_on_playback() {
    let mut harness = element_history_harness();
    harness.dispatch_element(KeyCode::Up);
    let player_mode = harness
      .dispatch_element(KeyCode::Char(' '))
      .new_mode
      .unwrap();
    harness
      .dispatch(&player_mode, KeyEvent::from(KeyCode::Char(' ')))
      .unwrap();
    harness.dispatch_element(KeyCode::Up);
    assert_eq!(harness.state.undo_history().len(), 3);
  }

  #[test]
  fn history_shortcuts_dispatch_in_all_edit_modes() {
    for mode in history_edit_modes() {
      let mut harness = HistoryHarness::new(song_with_unsaved_changes(), Player::default());
      let (result, show) = harness.dispatch(&mode, undo_shortcut()).unwrap();
      assert!(result.handled && !show);
      assert_eq!(result.banner.unwrap().text, "Undo: Rename song");
      assert_eq!(harness.state.song_title(), "Test song");
      for ch in ['z', 'Z'] {
        let (result, show) = harness
          .dispatch(
            &mode,
            KeyEvent::new(
              KeyCode::Char(ch),
              KeyModifiers::CONTROL | KeyModifiers::SHIFT,
            ),
          )
          .unwrap();
        assert!(result.handled && show);
        assert_eq!(harness.state.redo_history().len(), 1);
      }
      let (result, show) = harness
        .dispatch(
          &mode,
          KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL),
        )
        .unwrap();
      assert!(result.handled && !show);
      assert_eq!(harness.state.song_title(), "Changed");
    }
  }

  #[test]
  fn history_shortcuts_warn_when_slot_occurrence_is_ambiguous() {
    let mut state = minimal_song();
    state.test_sequence_mut().duplicate_focused_title();
    state
      .execute(Command::EditSlot {
        target: SlotTarget {
          pattern_index: 0,
          row_index: 0,
          track_index: 0,
        },
        edit: SlotEdit::SetEffect(Some(Effect::Note(NoteEffect::Delay(
          TwoDigits::new(1).unwrap(),
        )))),
      })
      .unwrap()
      .unwrap();
    let mut harness = HistoryHarness::new(state, Player::default());
    for (key, message, effect_present) in [
      (undo_shortcut(), "Undo: Set effect", false),
      (
        KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL),
        "Redo: Set effect",
        true,
      ),
    ] {
      let (result, _) = harness.dispatch(&UIMode::EditPattern, key).unwrap();
      let banner = result
        .banner
        .expect("ambiguous location must show a banner");
      assert_eq!(banner.text, message);
      assert_eq!(banner.style, INFO_BANNER_STYLE);
      assert_eq!(harness.state.sequence().focus_index, 1);
      assert_eq!(
        harness.state.get_current_pattern().get_slot(0, 0).is_some(),
        effect_present
      );
    }
  }

  #[test]
  fn history_shortcuts_warn_for_save_normalization() {
    let mut state = layered_navigation_song();
    let directory = tempfile::tempdir().unwrap();
    state
      .save_to_file(&directory.path().join("song.json"))
      .unwrap();
    assert_eq!(
      state.patterns()[0].get_note(0, 0).unwrap().velocity,
      Velocity(60)
    );
    *state.sequence_focus_mut() = 2;
    state.focus.row_index = 1;
    let mut harness = HistoryHarness::new(state, Player::default());
    for (key, message, velocity) in [
      (undo_shortcut(), "Undo: Normalize velocities", 70),
      (
        KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL),
        "Redo: Normalize velocities",
        60,
      ),
    ] {
      let (result, _) = harness.dispatch(&UIMode::EditPattern, key).unwrap();
      assert_eq!(result.banner.unwrap().text, message);
      assert_eq!(
        (
          harness.state.sequence().focus_index,
          harness.state.focus.row_index
        ),
        (2, 1)
      );
      assert_eq!(
        harness.state.patterns()[0].get_note(0, 0).unwrap().velocity,
        Velocity(velocity)
      );
    }
  }

  #[test]
  fn history_shortcuts_warn_for_ambiguous_externally_applied_slot_edit() {
    let mut source = minimal_song();
    source.test_sequence_mut().duplicate_focused_title();
    source.set_focused_note_effect(Some(Effect::Note(NoteEffect::Delay(
      TwoDigits::new(1).unwrap(),
    ))));
    let transaction = source.undo_history().last().unwrap().clone();
    let mut state = minimal_song();
    state.test_sequence_mut().duplicate_focused_title();
    state.apply_transaction(&transaction).unwrap();
    let mut harness = HistoryHarness::new(state, Player::default());
    let (result, _) = harness
      .dispatch(&UIMode::EditPattern, undo_shortcut())
      .unwrap();
    assert_eq!(result.banner.unwrap().text, "Undo: Set effect");
    assert_eq!(harness.state.sequence().focus_index, 1);
  }

  #[test]
  fn history_shortcut_warns_if_recorded_slot_location_no_longer_matches() {
    let mut state = minimal_song();
    state.insert_new_pattern();
    state.set_focused_note_effect(Some(Effect::Note(NoteEffect::Delay(
      TwoDigits::new(1).unwrap(),
    ))));
    state.test_sequence_mut().titles.swap(0, 1);
    let mut harness = HistoryHarness::new(state, Player::default());
    let (result, _) = harness
      .dispatch(&UIMode::EditPattern, undo_shortcut())
      .unwrap();
    assert_eq!(result.banner.unwrap().text, "Undo: Set effect");
    assert_eq!(harness.state.sequence().focus_index, 1);
  }

  #[test]
  fn history_shortcuts_do_not_warn_for_known_history() {
    let mut state = minimal_song();
    state.set_focused_note_effect(Some(Effect::Note(NoteEffect::Delay(
      TwoDigits::new(1).unwrap(),
    ))));
    let mut harness = HistoryHarness::new(state, Player::default());
    assert!(
      harness
        .dispatch(&UIMode::EditPattern, undo_shortcut())
        .unwrap()
        .0
        .banner
        .is_none()
    );
  }

  #[test]
  fn dialog_captures_history_shortcuts() {
    let mut harness = harness_with_undo_and_redo();
    harness.dialog = Some(pattern_title_dialog(&harness.state));
    for key in history_shortcuts() {
      let (_, show) = harness.dispatch(&UIMode::EditPattern, key).unwrap();
      assert!(!show);
      assert_eq!(harness.state.undo_history().len(), 1);
      assert_eq!(harness.state.redo_history().len(), 1);
    }
  }

  #[test]
  fn history_shortcuts_are_inactive_in_player_mode() {
    let mut harness = harness_with_undo_and_redo();
    harness
      .player
      .start(&harness.state, &mut SilentMidiSink, Instant::now())
      .unwrap();
    let deadline = harness.player.next_deadline();
    let mode = UIMode::Player {
      previous_mode: Box::new(UIMode::EditPattern),
    };
    for key in history_shortcuts() {
      let (result, show) = harness.dispatch(&mode, key).unwrap();
      assert!(!result.handled && !show);
      assert_eq!(harness.state.undo_history().len(), 1);
      assert_eq!(harness.state.redo_history().len(), 1);
      assert_eq!(harness.player.next_deadline(), deadline);
    }
  }

  #[test]
  fn undo_shortcut_synchronizes_structural_edits() {
    let (state, player) = history_with_second_pattern_focused();
    let mut harness = HistoryHarness::new(state, player);
    harness.sequence_scroll.set_offset((0, 10).into());
    harness.pattern_scroll.set_offset((0, 50).into());
    harness
      .dispatch(&UIMode::EditPattern, undo_shortcut())
      .unwrap();
    assert_history_clamped(
      &harness.state,
      &harness.player,
      &harness.sequence_scroll,
      &harness.pattern_scroll,
    );
  }

  #[test]
  fn history_shortcuts_show_banner_for_new_song() {
    for mode in history_edit_modes() {
      let mut harness = HistoryHarness::new(minimal_song(), Player::default());
      harness.assert_empty_history_banner(&mode, undo_shortcut(), "Nothing to undo");
      harness.assert_empty_history_banner(&mode, redo_shortcut(), "Nothing to redo");
    }
  }

  #[test]
  fn history_shortcuts_show_banner_when_only_opposite_history_exists() {
    for mode in history_edit_modes() {
      let mut state = minimal_song();
      state.set_focused_note_effect(Some(Effect::Note(NoteEffect::Delay(
        TwoDigits::new(1).unwrap(),
      ))));
      let mut harness = HistoryHarness::new(state, Player::default());
      harness.assert_empty_history_banner(&mode, redo_shortcut(), "Nothing to redo");
      assert!(harness.state.undo().unwrap());
      harness.assert_empty_history_banner(&mode, undo_shortcut(), "Nothing to undo");
      assert!(harness.state.redo().unwrap());
      harness.assert_empty_history_banner(&mode, redo_shortcut(), "Nothing to redo");
    }
  }

  #[test]
  fn undo_shortcut_propagates_replay_errors() {
    let mut state = minimal_song();
    state.insert_new_pattern();
    // Alter the sequence outside the transaction to make its inverse stale.
    state.test_sequence_mut().loop_region = Some((0, 0));
    let mut harness = HistoryHarness::new(state, Player::default());
    assert!(
      harness
        .dispatch(&UIMode::EditPattern, undo_shortcut())
        .is_err()
    );
    assert_eq!(harness.state.undo_history().len(), 1);
  }

  #[test]
  fn history_format_shows_empty_and_partial_stacks() {
    let mut state = minimal_song();
    assert_eq!(
      format_history(&state),
      concat!(
        "╭───────────────────────────────────────\n",
        "│ ꠵ Undo stack\n",
        "  (no history)\n",
        "  --------------------------------------\n",
        "  (no history)\n",
        "│ ꠵ Redo stack\n",
        "╰───────────────────────────────────────"
      )
    );
    state.rename_song("Edited".to_owned()).unwrap();
    state.rename_focused_pattern("Renamed".to_owned()).unwrap();
    state.undo().unwrap();
    assert_eq!(
      format_history(&state),
      concat!(
        "╭───────────────────────────────────────\n",
        "│ ꠵ Undo stack\n",
        "  1. Rename song\n",
        "  --------------------------------------\n",
        "  1. Rename pattern — Pattern\n",
        "│ ꠵ Redo stack\n",
        "╰───────────────────────────────────────"
      )
    );
    state.undo().unwrap();
    assert_eq!(
      format_history(&state),
      concat!(
        "╭───────────────────────────────────────\n",
        "│ ꠵ Undo stack\n",
        "  (no history)\n",
        "  --------------------------------------\n",
        "  1. Rename song\n",
        "  2. Rename pattern — Pattern\n",
        "│ ꠵ Redo stack\n",
        "╰───────────────────────────────────────"
      )
    );
  }

  #[test]
  fn history_format_limits_each_stack_to_six_nearest_entries() {
    let mut state = minimal_song();
    // Alternating descriptions make ordering visible on both sides of the separator.
    for index in 0..8 {
      state.rename_song(format!("Song {index}")).unwrap();
      state
        .rename_focused_pattern(format!("Pattern {index}"))
        .unwrap();
    }
    for _ in 0..8 {
      state.undo().unwrap();
    }
    assert_eq!(
      format_history(&state),
      concat!(
        "╭───────────────────────────────────────\n",
        "│ ꠵ Undo stack\n",
        "  6. Rename song\n",
        "  5. Rename pattern — Pattern 0\n",
        "  4. Rename song\n",
        "  3. Rename pattern — Pattern 1\n",
        "  2. Rename song\n",
        "  1. Rename pattern — Pattern 2\n",
        "  --------------------------------------\n",
        "  1. Rename song\n",
        "  2. Rename pattern — Pattern 3\n",
        "  3. Rename song\n",
        "  4. Rename pattern — Pattern 4\n",
        "  5. Rename song\n",
        "  6. Rename pattern — Pattern 5\n",
        "│ ꠵ Redo stack\n",
        "╰───────────────────────────────────────"
      )
    );
  }

  #[test]
  fn history_format_keeps_original_locations_across_rename_and_undo() {
    fn assert_original_locations(state: &AppState) {
      let history = format_history(state);
      for entry in [
        "Set effect — Pattern / Bass / row 1",
        "Duplicate sequence title — sequence 1: Pattern",
        "Duplicate sequence title — sequence 2: Pattern",
        "Rename pattern — Pattern",
      ] {
        assert!(history.contains(entry), "missing {entry} in {history}");
      }
    }

    let mut state = minimal_song();
    state.test_track_titles_mut().push("Bass".to_owned());
    state
      .execute(Command::EditSlot {
        target: SlotTarget {
          pattern_index: 0,
          track_index: 1,
          row_index: 0,
        },
        edit: SlotEdit::SetEffect(Some(Effect::Note(NoteEffect::Delay(
          TwoDigits::new(1).unwrap(),
        )))),
      })
      .unwrap();
    state
      .execute(Command::EditSequence {
        index: 0,
        edit: SequenceEdit::Duplicate,
      })
      .unwrap();
    state
      .execute(Command::EditSequence {
        index: 1,
        edit: SequenceEdit::Duplicate,
      })
      .unwrap();
    state.rename_focused_pattern("Renamed".to_owned()).unwrap();

    assert_original_locations(&state);
    for _ in 0..4 {
      state.undo().unwrap();
    }
    assert_original_locations(&state);
    state.redo().unwrap();
    assert_original_locations(&state);
  }
}

fn handle_edit_pattern_element_event(
  state: &mut AppState,
  key: KeyEvent,
) -> Result<HandleEventResult> {
  let mut new_mode: Option<UIMode> = None;
  let mut handled = false;

  if matches!(
    key.code,
    KeyCode::Up
      | KeyCode::Down
      | KeyCode::PageUp
      | KeyCode::PageDown
      | KeyCode::Home
      | KeyCode::End
  ) {
    state.begin_slot_edit_group();
  }

  match key.code {
    KeyCode::Up => {
      state.edit_pattern_elements(ElementEdit::Adjust {
        increase: true,
        small_step: true,
      })?;
      handled = true;
    }
    KeyCode::Down => {
      state.edit_pattern_elements(ElementEdit::Adjust {
        increase: false,
        small_step: true,
      })?;
      handled = true;
    }
    KeyCode::PageUp => {
      state.edit_pattern_elements(ElementEdit::Adjust {
        increase: true,
        small_step: false,
      })?;
      handled = true;
    }
    KeyCode::PageDown => {
      state.edit_pattern_elements(ElementEdit::Adjust {
        increase: false,
        small_step: false,
      })?;
      handled = true;
    }
    KeyCode::Home => {
      state.edit_pattern_elements(ElementEdit::SetBound { maximum: false })?;
      handled = true;
    }
    KeyCode::End => {
      state.edit_pattern_elements(ElementEdit::SetBound { maximum: true })?;
      handled = true;
    }
    KeyCode::Enter if key.modifiers == KeyModifiers::CONTROL => {
      state.copy_focused_note_attributes_to_editor_settings();
      state.end_slot_edit_group();
      new_mode = Some(UIMode::EditPattern);
      handled = true;
    }
    KeyCode::Enter | KeyCode::Esc => {
      state.end_slot_edit_group();
      new_mode = Some(UIMode::EditPattern);
      handled = true;
    }
    _ => {}
  }

  Ok(HandleEventResult {
    handled,
    quit: false,
    delete_pattern: false,
    new_mode,
    banner: None,
    dialog: None,
    viewport_sync: ViewportSync::None,
  })
}

fn handle_edit_settings_event(
  state: &mut AppState,
  key: KeyEvent,
  current_setting: EditorSettingFocus,
) -> HandleEventResult {
  let mut new_mode: Option<UIMode> = None;
  let mut handled = false;

  let max_instrument = state
    .instruments()
    .max_index()
    .unwrap_or(InstrumentIndex(0));

  match key.code {
    KeyCode::Up => {
      state
        .editor_settings
        .increase(current_setting, true, max_instrument);
      handled = true;
    }
    KeyCode::Down => {
      state
        .editor_settings
        .decrease(current_setting, true, max_instrument);
      handled = true;
    }
    KeyCode::PageUp => {
      state
        .editor_settings
        .increase(current_setting, false, max_instrument);
      handled = true;
    }
    KeyCode::PageDown => {
      state
        .editor_settings
        .decrease(current_setting, false, max_instrument);
      handled = true;
    }
    KeyCode::Home => {
      state.editor_settings.set_to_minimum(current_setting);
      handled = true;
    }
    KeyCode::End => {
      state
        .editor_settings
        .set_to_maximum(current_setting, max_instrument);
      handled = true;
    }
    KeyCode::Char('z') => {
      new_mode = Some(UIMode::EditSetting(EditorSettingFocus::Octave));
      handled = true;
    }
    KeyCode::Char('x') => {
      new_mode = Some(UIMode::EditSetting(EditorSettingFocus::Velocity));
      handled = true;
    }
    KeyCode::Char('c') => {
      new_mode = Some(UIMode::EditSetting(EditorSettingFocus::Step));
      handled = true;
    }
    KeyCode::Char('v') => {
      new_mode = Some(UIMode::EditSetting(EditorSettingFocus::Instrument));
      handled = true;
    }
    KeyCode::Left => {
      new_mode = Some(UIMode::EditSetting(current_setting.previous()));
      handled = true;
    }
    KeyCode::Right => {
      new_mode = Some(UIMode::EditSetting(current_setting.next()));
      handled = true;
    }
    KeyCode::Enter | KeyCode::Esc => {
      new_mode = Some(UIMode::EditPattern);
      handled = true;
    }
    _ => {}
  }

  HandleEventResult {
    handled,
    quit: false,
    delete_pattern: false,
    new_mode,
    banner: None,
    dialog: None,
    viewport_sync: ViewportSync::None,
  }
}

fn handle_player_event(
  state: &AppState,
  player: &mut Player,
  midi: &mut dyn MidiSink,
  key: KeyEvent,
  now: Instant,
) -> Result<HandleEventResult> {
  let handled = match key.code {
    KeyCode::Home => {
      player.restart(state, midi, now)?;
      true
    }
    KeyCode::PageUp => {
      player.previous_pattern(state, midi, now)?;
      true
    }
    KeyCode::PageDown => {
      player.next_pattern(state, midi, now)?;
      true
    }
    _ => false,
  };

  Ok(HandleEventResult {
    handled,
    quit: false,
    delete_pattern: false,
    new_mode: None,
    banner: None,
    dialog: None,
    viewport_sync: if handled {
      ViewportSync::PlayerPosition
    } else {
      ViewportSync::None
    },
  })
}

/// Handle history before mode-specific keys, but only after dialogs have captured input.
fn handle_history_shortcut(
  mode: &UIMode,
  key: KeyEvent,
  state: &mut AppState,
  context: &mut EventContext<'_>,
) -> Result<Option<HandleEventResult>> {
  if matches!(mode, UIMode::Player { .. }) {
    return Ok(None);
  }

  let direction = match (key.code, key.modifiers) {
    (KeyCode::Char('z'), KeyModifiers::CONTROL) => HistoryDirection::Undo,
    (KeyCode::Char('y'), KeyModifiers::CONTROL) => HistoryDirection::Redo,
    (KeyCode::Char('z' | 'Z'), modifiers)
      if modifiers == KeyModifiers::CONTROL | KeyModifiers::SHIFT =>
    {
      context.show_history = true;
      return Ok(Some(HandleEventResult {
        handled: true,
        ..Default::default()
      }));
    }
    _ => return Ok(None),
  };
  let changed = traverse_history(
    direction,
    state,
    context.player,
    context.sequence_scroll_state,
    context.pattern_scroll_state,
    (
      context.viewports.sequence_height,
      context.viewports.pattern_size,
    ),
  )?;
  Ok(Some(HandleEventResult {
    handled: true,
    banner: if changed {
      undo_redo_banner(state, direction)
    } else {
      let message = match direction {
        HistoryDirection::Undo => "Nothing to undo",
        HistoryDirection::Redo => "Nothing to redo",
      };
      Some(Banner::with_timeout(
        message.to_string(),
        INFO_BANNER_STYLE,
        BANNER_TIMEOUT,
      ))
    },
    ..Default::default()
  }))
}

/// Report undo/redo action when focus location is unavailable; see [`crate::state::edit`]
/// for the history rules.
fn undo_redo_banner(state: &AppState, direction: HistoryDirection) -> Option<Banner> {
  let (transaction, action, undo) = match direction {
    HistoryDirection::Undo => (state.redo_history().last(), "Undo", true),
    HistoryDirection::Redo => (state.undo_history().last(), "Redo", false),
  };
  let transaction = transaction.expect("successful history traversal moves a transaction");
  transaction.history_focus_unavailable(state, undo).then(|| {
    Banner::with_timeout(
      format!("{action}: {}", transaction.description()),
      INFO_BANNER_STYLE,
      BANNER_TIMEOUT,
    )
  })
}

fn handle_clipboard_shortcut(
  key: KeyEvent,
  state: &mut AppState,
  clipboard: &mut dyn Clipboard,
) -> Option<HandleEventResult> {
  let (operation, result) = match (key.code, key.modifiers) {
    (KeyCode::Char('c'), KeyModifiers::CONTROL) => ("copy", clipboard::copy(state, clipboard)),
    (KeyCode::Char('x'), KeyModifiers::CONTROL) => {
      ("cut", clipboard::cut(state, clipboard).map(|_| ()))
    }
    (KeyCode::Char('v'), KeyModifiers::CONTROL) => (
      "paste",
      clipboard::paste(state, clipboard, false).map(|_| ()),
    ),
    (KeyCode::Char('v' | 'V'), modifiers)
      if modifiers == KeyModifiers::CONTROL | KeyModifiers::SHIFT =>
    {
      (
        "paste",
        clipboard::paste(state, clipboard, true).map(|_| ()),
      )
    }
    _ => return None,
  };
  Some(HandleEventResult {
    handled: true,
    banner: result.err().map(|error| {
      Banner::with_timeout(
        format!("Failed to {operation}: {error:#}"),
        ERROR_BANNER_STYLE,
        BANNER_TIMEOUT,
      )
    }),
    ..Default::default()
  })
}

fn handle_event_with_instruments(
  mode: &UIMode,
  event: Event,
  state: &mut AppState,
  context: &mut EventContext<'_>,
  instruments: &mut InstrumentList,
) -> Result<HandleEventResult> {
  if context.optional_dialog.is_some() {
    return handle_event(mode, event, state, context);
  }
  if let Event::Key(key) = event {
    // Legacy terminals report Ctrl+M as Enter; only the distinct key opens the list.
    if key.code == KeyCode::Char('m') && key.modifiers == KeyModifiers::CONTROL {
      if !instruments.visible {
        instruments.open(state);
      }
      return Ok(HandleEventResult {
        handled: true,
        ..Default::default()
      });
    }
    if instruments.visible {
      // Reuse global handling, including the existing playback history restriction.
      let global = matches!(
        (key.code, key.modifiers),
        (KeyCode::Char(' '), KeyModifiers::NONE)
          | (KeyCode::Char('s' | 'q' | 'z' | 'y'), KeyModifiers::CONTROL)
      ) || matches!(
        (key.code, key.modifiers),
        (KeyCode::Char('z' | 'Z'), modifiers)
          if modifiers == KeyModifiers::CONTROL | KeyModifiers::SHIFT
      );
      if !global {
        instruments.handle_key(key, state)?;
        return Ok(HandleEventResult {
          handled: true,
          ..Default::default()
        });
      }
    }
  } else if instruments.visible {
    return Ok(HandleEventResult::default());
  }
  handle_event(mode, event, state, context)
}

fn handle_event(
  mode: &UIMode,
  event: Event,
  state: &mut AppState,
  context: &mut EventContext<'_>,
) -> Result<HandleEventResult> {
  let handled = matches!(event, Event::Key(_));

  if let Some(dialog) = context.optional_dialog.as_mut() {
    if let ComponentAction::Close = dialog.handle_event(event, state)? {
      *context.optional_dialog = None;
    }
    return Ok(HandleEventResult {
      handled,
      quit: false,
      delete_pattern: false,
      new_mode: None,
      banner: None,
      dialog: None,
      viewport_sync: ViewportSync::None,
    });
  }

  let Event::Key(key) = event else {
    return Ok(HandleEventResult {
      handled: false,
      quit: false,
      delete_pattern: false,
      new_mode: None,
      banner: None,
      dialog: None,
      viewport_sync: ViewportSync::None,
    });
  };

  if let Some(result) = handle_history_shortcut(mode, key, state, context)? {
    return Ok(result);
  }

  if key.code == KeyCode::Char(' ') && key.modifiers == KeyModifiers::NONE {
    if let UIMode::Player { previous_mode } = mode {
      context.player.stop();
      return Ok(HandleEventResult {
        handled: true,
        quit: false,
        delete_pattern: false,
        new_mode: Some((**previous_mode).clone()),
        banner: None,
        dialog: None,
        viewport_sync: ViewportSync::None,
      });
    }

    state.end_slot_edit_group();
    context.player.start(state, context.midi, context.now)?;
    return Ok(HandleEventResult {
      handled: true,
      quit: false,
      delete_pattern: false,
      new_mode: Some(UIMode::Player {
        previous_mode: Box::new(mode.clone()),
      }),
      banner: None,
      dialog: None,
      viewport_sync: ViewportSync::PlayerPosition,
    });
  }

  if key.code == KeyCode::Char('s') && key.modifiers == KeyModifiers::CONTROL {
    let banner = match state.save_to_file(context.song_file_path) {
      Ok(()) => Banner::with_timeout(
        format!("Saved {}", context.song_file_path.display()),
        INFO_BANNER_STYLE,
        BANNER_TIMEOUT,
      ),
      Err(err) => Banner::save_failure(context.song_file_path, &err),
    };
    return Ok(HandleEventResult {
      handled: true,
      quit: false,
      delete_pattern: false,
      new_mode: None,
      banner: Some(banner),
      dialog: None,
      viewport_sync: ViewportSync::None,
    });
  }

  if key.code == KeyCode::Char('q') && key.modifiers == KeyModifiers::CONTROL {
    state.end_slot_edit_group();
    return Ok(HandleEventResult {
      handled: true,
      quit: true,
      delete_pattern: false,
      new_mode: None,
      banner: None,
      dialog: None,
      viewport_sync: ViewportSync::None,
    });
  }

  if matches!(mode, UIMode::EditPattern)
    && let Some(result) = handle_clipboard_shortcut(key, state, context.clipboard)
  {
    return Ok(result);
  }

  match mode {
    UIMode::EditPattern => handle_edit_pattern_event(
      state,
      context.pattern_scroll_state,
      context.player,
      context.midi,
      key,
    ),
    UIMode::EditPatternElement => handle_edit_pattern_element_event(state, key),
    UIMode::EditSequence => {
      let result = handle_edit_sequence_event(state, context.viewports, key);
      // Prevent sequence edits from leaving the stopped playback position outside the song
      context.player.normalize_position(state);
      Ok(result)
    }
    UIMode::EditSetting(setting) => {
      let result = handle_edit_settings_event(state, key, *setting);
      Ok(result)
    }
    UIMode::Player { .. } => {
      handle_player_event(state, context.player, context.midi, key, context.now)
    }
  }
}

/// Align editor focus and scrolling with the current playback position.
fn sync_player_position(
  state: &mut AppState,
  player: &Player,
  sequence_scroll_state: &mut ScrollViewState,
  pattern_scroll_state: &mut ScrollViewState,
  viewports: Viewports,
) {
  *state.sequence_focus_mut() = player.state().sequence_index;
  state.focus.row_index = player.state().row_index;
  state.refocus_pattern();
  scroll_focused_sequence_into_view(
    state.sequence(),
    sequence_scroll_state,
    viewports.sequence_height,
  );
  scroll_cursor_into_view(state, pattern_scroll_state, viewports.pattern_size);
}

fn sync_viewport(
  viewport_sync: ViewportSync,
  state: &mut AppState,
  player: &Player,
  sequence_scroll_state: &mut ScrollViewState,
  pattern_scroll_state: &mut ScrollViewState,
  viewports: Viewports,
) {
  match viewport_sync {
    ViewportSync::None => {}
    ViewportSync::Pattern => {
      scroll_cursor_into_view(state, pattern_scroll_state, viewports.pattern_size);
    }
    ViewportSync::Sequence => {
      scroll_focused_sequence_into_view(
        state.sequence(),
        sequence_scroll_state,
        viewports.sequence_height,
      );
    }
    ViewportSync::PatternAndSequence => {
      scroll_cursor_into_view(state, pattern_scroll_state, viewports.pattern_size);
      scroll_focused_sequence_into_view(
        state.sequence(),
        sequence_scroll_state,
        viewports.sequence_height,
      );
    }
    ViewportSync::PlayerPosition => {
      sync_player_position(
        state,
        player,
        sequence_scroll_state,
        pattern_scroll_state,
        viewports,
      );
    }
  }
}

/// Direction in which to traverse the editor's session history.
#[derive(Clone, Copy)]
pub enum HistoryDirection {
  Undo,
  Redo,
}

/// Traverse history while stopped and synchronize the player and structural edit viewports.
pub fn traverse_history(
  direction: HistoryDirection,
  state: &mut AppState,
  player: &mut Player,
  sequence_scroll_state: &mut ScrollViewState,
  pattern_scroll_state: &mut ScrollViewState,
  viewport_sizes: (u16, Size),
) -> Result<bool> {
  anyhow::ensure!(
    player.next_deadline().is_none(),
    "Cannot traverse history while playing"
  );
  let history = match direction {
    HistoryDirection::Undo => state.undo_history(),
    HistoryDirection::Redo => state.redo_history(),
  };
  // Inspect the entry before replay moves it to the opposite history stack.
  let structural = history.last().is_some_and(|transaction| {
    transaction.events().any(|event| {
      matches!(
        event,
        EditEvent::SequenceChanged { .. } | EditEvent::PatternChanged { .. }
      )
    })
  });
  let has_focus_target = history
    .last()
    .is_some_and(|transaction| transaction.has_history_focus());
  let previous_focus = (
    state.sequence().focus_index,
    state.focus.row_index,
    state.focus.track_index,
  );
  let changed = match direction {
    HistoryDirection::Undo => state.undo()?,
    HistoryDirection::Redo => state.redo()?,
  };
  if changed {
    if structural {
      player.normalize_position(state);
    }
    let focus = (
      state.sequence().focus_index,
      state.focus.row_index,
      state.focus.track_index,
    );
    if structural || has_focus_target || focus != previous_focus {
      sync_viewport(
        ViewportSync::PatternAndSequence,
        state,
        player,
        sequence_scroll_state,
        pattern_scroll_state,
        Viewports {
          sequence_height: viewport_sizes.0,
          pattern_size: viewport_sizes.1,
        },
      );
    }
  }
  Ok(changed)
}

fn format_history_entry(index: usize, transaction: &crate::state::edit::Transaction) -> String {
  let context = transaction
    .history_context()
    .map(|context| format!(" — {context}"))
    .unwrap_or_default();
  format!("  {}. {}{context}", index + 1, transaction.description())
}

fn format_history(state: &AppState) -> String {
  let mut lines = vec![
    "╭───────────────────────────────────────".to_string(),
    "│ ꠵ Undo stack".to_string(),
  ];
  let undo = state.undo_history();
  let redo = state.redo_history();
  if undo.is_empty() {
    lines.push("  (no history)".to_owned());
  } else {
    // Both stacks have their next entry last. Show the closest undo at the bottom.
    for (index, transaction) in undo
      .iter()
      .rev()
      .take(HISTORY_DISPLAY_LIMIT)
      .enumerate()
      .rev()
    {
      lines.push(format_history_entry(index, transaction));
    }
  }
  lines.push("  --------------------------------------".to_owned());
  if redo.is_empty() {
    lines.push("  (no history)".to_owned());
  } else {
    for (index, transaction) in redo.iter().rev().take(HISTORY_DISPLAY_LIMIT).enumerate() {
      lines.push(format_history_entry(index, transaction));
    }
  }
  lines.push("│ ꠵ Redo stack".to_string());
  lines.push("╰───────────────────────────────────────".to_string());
  lines.join("\n")
}

/// Polls for input until the next playback deadline or the maximum poll timeout.
///
/// In player mode, processes due playback events after polling, even when input
/// is ready. `now` and `poll` are injected to allow deterministic testing.
/// Returns `(input_ready, ticked)` and propagates polling or playback errors.
fn poll_and_process_playback(
  mode: &UIMode,
  state: &AppState,
  player: &mut Player,
  midi: &mut dyn MidiSink,
  mut now: impl FnMut() -> Instant,
  poll: impl FnOnce(Duration) -> io::Result<bool>,
) -> Result<(bool, bool)> {
  let playing = matches!(mode, UIMode::Player { .. });
  let timeout = if playing {
    player
      .next_deadline()
      .expect("Player mode requires active playback")
      .saturating_duration_since(now())
      .min(MAX_EVENT_POLL_TIMEOUT)
  } else {
    MAX_EVENT_POLL_TIMEOUT
  };
  let input_ready = poll(timeout)?;
  let ticked = if playing {
    let current_time = now();
    if current_time
      >= player
        .next_deadline()
        .expect("Player mode requires active playback")
    {
      player.tick(state, midi, current_time)?;
      true
    } else {
      false
    }
  } else {
    false
  };
  Ok((input_ready, ticked))
}

fn confirm_and_delete_pattern(
  state: &mut AppState,
  player: &mut Player,
  confirm: impl FnOnce(&str, usize) -> Result<bool>,
) -> Result<(ViewportSync, Option<Banner>)> {
  if !state.can_delete_focused_pattern() {
    return Ok((
      ViewportSync::None,
      Some(Banner::with_timeout(
        DELETE_LAST_SONG_PATTERN_ERROR.to_owned(),
        ERROR_BANNER_STYLE,
        BANNER_TIMEOUT,
      )),
    ));
  }

  let title = &state.get_current_pattern().title;
  let references = state
    .sequence()
    .titles
    .iter()
    .filter(|existing| *existing == title)
    .count();
  if !confirm(title, references)? {
    return Ok((ViewportSync::None, None));
  }

  state.delete_focused_pattern()?;
  player.normalize_position(state);
  Ok((ViewportSync::PatternAndSequence, None))
}

fn take_player_banner(player: &mut Player) -> Option<Banner> {
  player
    .take_mapping_warning()
    .map(|warning| Banner::with_timeout(warning, ERROR_BANNER_STYLE, BANNER_TIMEOUT))
}

enum QuitOutcome {
  Quit,
  Cancel,
  SaveFailed(Banner),
}

fn save_before_quit(
  state: &mut AppState,
  song_file_path: &Path,
  choose: impl FnOnce(&[&str]) -> Result<usize>,
) -> Result<QuitOutcome> {
  if !state.has_unsaved_changes() {
    return Ok(QuitOutcome::Quit);
  }

  let file_name = song_file_path
    .file_name()
    .unwrap_or(song_file_path.as_os_str());
  let save_option = format!("Save to {}", file_name.display());
  match choose(&[&save_option, "Don't save", "Cancel"])? {
    0 => match state.save_to_file(song_file_path) {
      Ok(()) => Ok(QuitOutcome::Quit),
      Err(error) => Ok(QuitOutcome::SaveFailed(Banner::save_failure(
        song_file_path,
        &error,
      ))),
    },
    1 => Ok(QuitOutcome::Quit),
    2 => Ok(QuitOutcome::Cancel),
    _ => anyhow::bail!("Invalid quit choice"),
  }
}

pub fn run_app(
  terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
  song_file_path: &Path,
  mut state: AppState,
  midi: &mut dyn MidiSink,
  session: &mut TerminalSession,
  keyboard_enhancement_supported: bool,
) -> Result<()> {
  let mut mode = UIMode::EditPattern;
  let mut dialog: Option<InputDialog<AppState>> = None;
  let mut banner: Option<Banner> = None;
  let mut player = Player::default();
  let mut clipboard = SessionClipboard::default();
  let mut sequence_scroll_state = ScrollViewState::default();
  let mut pattern_scroll_state = ScrollViewState::default();
  let mut instrument_list = InstrumentList::default();
  let mut viewports = Viewports {
    sequence_height: 1,
    pattern_size: Size::new(1, 1),
  };

  loop {
    if banner.as_ref().is_some_and(Banner::is_expired) {
      banner = None;
    }
    if let Some(warning) = take_player_banner(&mut player) {
      banner = Some(warning);
    }

    draw_with_cursor(terminal, |frame| {
      let (sequence_height, pattern_size, cursor) = draw_ui(
        frame,
        DrawState {
          app: &state,
          player: &player,
          mode: &mode,
        },
        &mut sequence_scroll_state,
        &mut pattern_scroll_state,
        if instrument_list.visible {
          None
        } else {
          banner
            .as_ref()
            .map(|banner| (banner.text.as_str(), banner.style))
        },
        if instrument_list.visible {
          None
        } else {
          dialog.as_ref()
        },
      );
      viewports.sequence_height = sequence_height;
      viewports.pattern_size = pattern_size;
      if instrument_list.visible {
        // Keep editor viewports current for playback and restore dialogs above the list.
        instrument_list.draw(frame, &state);
        let cursor = dialog.as_ref().and_then(|dialog| dialog.draw(frame));
        if let Some(banner) = &banner {
          frame.render_widget(
            crate::ui::widgets::banner::Banner::new(&banner.text).style(banner.style),
            frame.area(),
          );
        }
        cursor
      } else {
        cursor
      }
    })?;

    let (input_ready, ticked) =
      poll_and_process_playback(&mode, &state, &mut player, midi, Instant::now, event::poll)?;
    if ticked {
      sync_player_position(
        &mut state,
        &player,
        &mut sequence_scroll_state,
        &mut pattern_scroll_state,
        viewports,
      );
    }

    if input_ready {
      let event = event::read()?;

      let (result, show_history) = {
        let mut context = EventContext {
          sequence_scroll_state: &mut sequence_scroll_state,
          pattern_scroll_state: &mut pattern_scroll_state,
          viewports,
          optional_dialog: &mut dialog,
          song_file_path,
          player: &mut player,
          midi,
          clipboard: &mut clipboard,
          now: Instant::now(),
          show_history: false,
        };
        let result = handle_event_with_instruments(
          &mode,
          event,
          &mut state,
          &mut context,
          &mut instrument_list,
        )?;
        (result, context.show_history)
      };

      if show_history {
        session.show_info(
          terminal,
          keyboard_enhancement_supported,
          &format_history(&state),
        )?;
      }

      if result.quit {
        if let UIMode::Player { previous_mode } = &mode {
          player.stop();
          mode = (**previous_mode).clone();
        }
        match save_before_quit(&mut state, song_file_path, |choices| {
          session.get_user_choice(
            terminal,
            keyboard_enhancement_supported,
            "⚠️ Unsaved changes:",
            choices,
            1,
            Some(0),
          )
        })? {
          QuitOutcome::Quit => break,
          QuitOutcome::Cancel => continue,
          QuitOutcome::SaveFailed(error_banner) => {
            banner = Some(error_banner);
            continue;
          }
        }
      }

      let mut viewport_sync = if result.handled {
        result.viewport_sync
      } else {
        ViewportSync::None
      };
      if result.delete_pattern {
        let (sync, error_banner) =
          confirm_and_delete_pattern(&mut state, &mut player, |title, references| {
            let question = format!(
              "⚠️ Delete pattern {title:?} and all {references} sequence reference(s)?\nDelete?"
            );
            session.get_user_confirmation(terminal, keyboard_enhancement_supported, &question)
          })?;
        viewport_sync = sync;
        if error_banner.is_some() {
          banner = error_banner;
        }
      }
      let mode_changed = result.new_mode.is_some();
      if let Some(new_mode) = result.new_mode {
        mode = new_mode;
      }

      if let Some(new_banner) = result.banner {
        banner = Some(new_banner);
      }

      if let Some(new_dialog) = result.dialog {
        dialog = Some(new_dialog);
      }

      if matches!(mode, UIMode::EditPattern) && mode_changed {
        state.refocus_pattern();
      }

      sync_viewport(
        viewport_sync,
        &mut state,
        &player,
        &mut sequence_scroll_state,
        &mut pattern_scroll_state,
        viewports,
      );
    }
  }

  Ok(())
}
