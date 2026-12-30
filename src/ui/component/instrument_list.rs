use anyhow::Result;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::widgets::{Clear, Paragraph};

use crate::state::AppState;
use crate::state::edit::{Command, InstrumentStateEdit};
use crate::state::instruments::{InstrumentIndex, InstrumentState};
use crate::ui::render::style::{FOCUSED_ROW_STYLE, TITLE_STYLE, default_block};

const INAUDIBLE_COLOR: Color = Color::Rgb(255, 125, 125);
const SOLO_COLOR: Color = Color::Rgb(120, 190, 255);

#[derive(Default)]
pub(crate) struct InstrumentList {
  pub visible: bool,
  selected: usize,
  offset: usize,
}

impl InstrumentList {
  pub fn open(&mut self, state: &mut AppState) {
    state.end_slot_edit_group();
    self.visible = true;
  }

  fn last_index(state: &AppState) -> Option<usize> {
    state
      .instruments()
      .max_index()
      .map(|index| usize::from(index.0))
  }

  pub fn handle_key(&mut self, key: KeyEvent, state: &mut AppState) -> Result<()> {
    if key.modifiers != KeyModifiers::NONE {
      return Ok(());
    }
    let last = Self::last_index(state);
    match key.code {
      KeyCode::Esc => self.visible = false,
      KeyCode::Up => self.selected = self.selected.saturating_sub(1),
      KeyCode::Down => {
        if let Some(last) = last {
          self.selected = self.selected.saturating_add(1).min(last);
        }
      }
      KeyCode::Home => self.selected = 0,
      KeyCode::End => self.selected = last.unwrap_or(0),
      KeyCode::Char('m' | 's') if last.is_some_and(|last| self.selected <= last) => {
        let edit = if key.code == KeyCode::Char('m') {
          InstrumentStateEdit::ToggleMute
        } else {
          InstrumentStateEdit::ToggleSolo
        };
        state.execute(Command::EditInstrumentState {
          index: InstrumentIndex(self.selected as u8),
          edit,
        })?;
      }
      _ => {}
    }
    Ok(())
  }

  pub fn draw(&mut self, frame: &mut Frame, state: &AppState) {
    let area = frame.area();
    frame.render_widget(Clear, area);
    frame.render_widget(default_block(), area);
    if area.height == 0 || area.width == 0 {
      return;
    }
    frame.render_widget(
      Paragraph::new("Instruments  |  m: mute  s: solo  Esc: close").style(TITLE_STYLE),
      Rect::new(area.x, area.y, area.width, 1),
    );
    let height = usize::from(area.height.saturating_sub(1));
    let Some(last) = Self::last_index(state) else {
      if height > 0 {
        frame.render_widget(
          Paragraph::new("No instruments"),
          Rect::new(area.x, area.y + 1, area.width, 1),
        );
      }
      self.selected = 0;
      self.offset = 0;
      return;
    };
    self.selected = self.selected.min(last);
    if height == 0 {
      return;
    }
    self.offset = self.offset.min(self.selected);
    if self.selected - self.offset >= height {
      self.offset = self.selected + 1 - height;
    }
    for (row, index) in (self.offset..=last).take(height).enumerate() {
      let index = InstrumentIndex(index as u8);
      let instrument = state
        .instruments()
        .get(index)
        .expect("configured instrument");
      let status = match instrument.state {
        InstrumentState::On => "On",
        InstrumentState::Mute => "Mute",
        InstrumentState::Solo => "Solo",
      };
      let color = match instrument.state {
        InstrumentState::Solo => Some(SOLO_COLOR),
        _ if !state.instruments().is_audible(index) => Some(INAUDIBLE_COLOR),
        _ => None,
      };
      let selected = usize::from(index.0) == self.selected;
      let line = format!(
        "{} {:02} [{status:<4}] {}",
        if selected { ">" } else { " " },
        index.0,
        instrument.name.0
      );
      let mut style = if selected {
        FOCUSED_ROW_STYLE
      } else {
        Style::default()
      };
      if let Some(color) = color {
        style = style.fg(color);
      }
      frame.render_widget(
        Paragraph::new(line).style(style),
        Rect::new(area.x, area.y + 1 + row as u16, area.width, 1),
      );
    }
  }
}

#[cfg(test)]
mod tests {
  use ratatui::Terminal;
  use ratatui::backend::TestBackend;

  use super::*;
  use crate::state::instruments::{InstrumentMetadata, InstrumentName, Instruments};
  use crate::state::minimal_song;

  // The instrument name follows the fixed-width index and state columns.
  const NAME_COLUMN: u16 = 12;

  fn instrument(name: String) -> InstrumentMetadata {
    InstrumentMetadata {
      name: InstrumentName(name),
      state: InstrumentState::On,
      velocity_boundaries: vec![],
    }
  }

  fn two_instruments() -> AppState {
    let mut state = minimal_song();
    *state.test_instruments_mut() = Instruments::DirectMapped(
      ["First", "Second"]
        .into_iter()
        .map(|name| instrument(name.to_owned()))
        .collect(),
    );
    state
  }

  fn row(terminal: &Terminal<TestBackend>, y: u16) -> String {
    let buffer = terminal.backend().buffer();
    (0..buffer.area.width)
      .map(|x| buffer[(x, y)].symbol())
      .collect()
  }

  #[test]
  fn list_scrolls_and_displays_explicit_and_effective_states() {
    let mut state = minimal_song();
    *state.test_instruments_mut() = Instruments::DirectMapped(
      (0..=u8::MAX)
        .map(|index| instrument(format!("Instrument {index}")))
        .collect(),
    );
    let mut list = InstrumentList::default();
    let mut terminal = Terminal::new(TestBackend::new(40, 4)).unwrap();
    list.handle_key(KeyCode::End.into(), &mut state).unwrap();
    list
      .handle_key(KeyCode::Char('s').into(), &mut state)
      .unwrap();
    terminal.draw(|frame| list.draw(frame, &state)).unwrap();
    assert!(row(&terminal, 2).contains("254 [On  ] Instrument 254"));
    assert!(row(&terminal, 3).contains("> 255 [Solo] Instrument 255"));

    list.handle_key(KeyCode::Home.into(), &mut state).unwrap();
    list
      .handle_key(KeyCode::Char('m').into(), &mut state)
      .unwrap();
    terminal.draw(|frame| list.draw(frame, &state)).unwrap();
    assert!(row(&terminal, 1).contains("> 00 [Mute] Instrument 0"));
    list.handle_key(KeyCode::Down.into(), &mut state).unwrap();
    list.handle_key(KeyCode::Up.into(), &mut state).unwrap();
    terminal.draw(|frame| list.draw(frame, &state)).unwrap();
    assert!(row(&terminal, 1).starts_with("> 00"));
  }

  #[test]
  fn selected_state_colors_and_labels_preserve_name_alignment() {
    use crate::ui::render::style::{DEFAULT_FG, FOCUSED_ROW_BG};

    let mut state = two_instruments();
    let mut list = InstrumentList::default();
    let mut terminal = Terminal::new(TestBackend::new(30, 3)).unwrap();
    for (key, label, color) in [
      (None, "On  ", DEFAULT_FG),
      (Some('m'), "Mute", INAUDIBLE_COLOR),
      (Some('s'), "Solo", SOLO_COLOR),
      (Some('s'), "On  ", DEFAULT_FG),
    ] {
      if let Some(key) = key {
        list
          .handle_key(KeyCode::Char(key).into(), &mut state)
          .unwrap();
      }
      terminal.draw(|frame| list.draw(frame, &state)).unwrap();
      assert!(row(&terminal, 1).starts_with(&format!("> 00 [{label}] First")));
      let buffer = terminal.backend().buffer();
      assert_eq!(buffer[(NAME_COLUMN, 1)].fg, color);
      assert_eq!(buffer[(NAME_COLUMN, 1)].bg, FOCUSED_ROW_BG);
    }
  }

  #[test]
  fn solo_colors_otherwise_on_instruments_as_inaudible() {
    let mut state = two_instruments();
    let mut list = InstrumentList::default();
    let mut terminal = Terminal::new(TestBackend::new(30, 3)).unwrap();
    list.handle_key(KeyCode::Down.into(), &mut state).unwrap();
    list
      .handle_key(KeyCode::Char('s').into(), &mut state)
      .unwrap();
    terminal.draw(|frame| list.draw(frame, &state)).unwrap();
    assert!(row(&terminal, 1).starts_with("  00 [On  ] First"));
    assert!(row(&terminal, 2).starts_with("> 01 [Solo] Second"));
    let buffer = terminal.backend().buffer();
    assert_eq!(buffer[(NAME_COLUMN, 1)].fg, INAUDIBLE_COLOR);
    assert_eq!(buffer[(NAME_COLUMN, 2)].fg, SOLO_COLOR);
  }

  #[test]
  fn empty_and_small_lists_are_safe() {
    let mut state = minimal_song();
    let mut list = InstrumentList::default();
    for key in [KeyCode::Up, KeyCode::Down, KeyCode::End, KeyCode::Char('m')] {
      list.handle_key(key.into(), &mut state).unwrap();
    }
    assert!(state.undo_history().is_empty());
    for (width, height) in [(1, 1), (2, 2), (20, 3)] {
      let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
      terminal.draw(|frame| list.draw(frame, &state)).unwrap();
      if width == 20 {
        assert!(row(&terminal, 1).contains("No instruments"));
      }
    }
  }
}
