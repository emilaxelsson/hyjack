use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Position, Rect, Size};
use ratatui::style::{Style, Stylize};
use ratatui::widgets::{Block, Cell, Row, Table};
use tui_scrollview::{ScrollView, ScrollViewState, ScrollbarVisibility};

use crate::state::editor_settings::{EditorSettingFocus, EditorSettings};
use crate::state::pattern::Note;
use crate::state::*;
use crate::ui::common::{UIMode, get_absolute_position, rect_from_origin};
use crate::ui::render::style::{
  BEHIND_FOCUSED_ROW_STYLE, BEHIND_INACTIVE_FOCUSED_ROW_STYLE, FOCUSED_ROW_BG, SUB_TITLE_BG,
  TITLE_STYLE, default_block,
};
use crate::ui::render::track::{
  TRACK_COLUMN_WIDTH, TrackActivity, draw_track_names, draw_tracks, track_column_offset,
  track_start_offset,
};
use crate::ui::widgets::title_block::TitleBlock;

struct NoteInfo {
  note: Option<Note>,
  instrument_name: String,
}

/// Compute the logical position of the current focus in the pattern area.
fn pattern_focus_position(state: &AppState) -> Position {
  let target = state.pattern_element_target();
  let cursor_x_offset =
    track_start_offset(target.slots.cursor.track_index) + track_column_offset(&target.column);
  Position {
    x: cursor_x_offset as u16,
    y: target.slots.cursor.row_index as u16,
  }
}

pub fn scroll_cursor_into_view(
  state: &AppState,
  pattern_scroll_state: &mut ScrollViewState,
  viewport_size: Size,
) {
  let focus_position = pattern_focus_position(state);
  let mut scroll_offset = pattern_scroll_state.offset();
  let viewport_width = viewport_size.width.max(1);
  let viewport_height = viewport_size.height.max(1);
  let current_track_start = track_start_offset(state.focus.track_index) as u16;
  let current_track_end = current_track_start + TRACK_COLUMN_WIDTH.saturating_sub(1);
  let last_visible_row = scroll_offset
    .y
    .saturating_add(viewport_height.saturating_sub(1));
  let last_visible_column = scroll_offset
    .x
    .saturating_add(viewport_width.saturating_sub(1));

  if focus_position.y <= scroll_offset.y {
    scroll_offset.y = focus_position.y.saturating_sub(1);
  }

  if focus_position.y >= last_visible_row {
    scroll_offset.y = focus_position
      .y
      .saturating_sub(viewport_height.saturating_sub(2));
  }

  if current_track_end > last_visible_column {
    scroll_offset.x = current_track_end
      .saturating_add(1)
      .saturating_sub(viewport_width);
  }

  if current_track_start < scroll_offset.x {
    scroll_offset.x = current_track_start;
  }

  pattern_scroll_state.set_offset(scroll_offset);
}

/// Compute the effective visible viewport inside the pattern panel after accounting for
/// scrollbars that may appear when the content overflows in either dimension.
fn scrollable_viewport_size(inner_area: Rect, content_size: Size) -> Size {
  let mut viewport_width = inner_area.width;
  let mut viewport_height = inner_area.height;

  // Iterate until the scrollbar decision is stable, because adding a vertical scrollbar
  // reduces width and can force a horizontal scrollbar, and vice versa.
  loop {
    let has_vertical_scrollbar = content_size.height > viewport_height;
    let has_horizontal_scrollbar = content_size.width > viewport_width;
    let next_width = inner_area
      .width
      .saturating_sub(u16::from(has_vertical_scrollbar));
    let next_height = inner_area
      .height
      .saturating_sub(u16::from(has_horizontal_scrollbar));

    if next_width == viewport_width && next_height == viewport_height {
      return Size::new(viewport_width, viewport_height);
    }

    viewport_width = next_width;
    viewport_height = next_height;
  }
}

fn is_focus_visible(
  focus_position: Position,
  scroll_offset: Position,
  viewport_size: Size,
) -> bool {
  let viewport_width = viewport_size.width.max(1);
  let viewport_height = viewport_size.height.max(1);

  focus_position.x >= scroll_offset.x
    && focus_position.x < scroll_offset.x.saturating_add(viewport_width)
    && focus_position.y >= scroll_offset.y
    && focus_position.y < scroll_offset.y.saturating_add(viewport_height)
}

fn draw_pattern_details(
  frame: &mut Frame<'_>,
  note: NoteInfo,
  editor_settings: EditorSettings,
  editor_instrument_name: &str,
  focused_setting: Option<EditorSettingFocus>,
  area: Rect,
) {
  let instr_ix = note
    .note
    .as_ref()
    .map(|n| format!("{:2}", n.instrument.0))
    .unwrap_or(" -".to_string());
  let editing_instr = format!(
    "{:2}/{}",
    editor_settings.instrument.0, editor_instrument_name
  );

  let mut octave_bg = SUB_TITLE_BG;
  let mut velocity_bg = SUB_TITLE_BG;
  let mut step_bg = SUB_TITLE_BG;
  let mut instr_bg = SUB_TITLE_BG;

  if let Some(setting) = focused_setting {
    match setting {
      EditorSettingFocus::Octave => octave_bg = FOCUSED_ROW_BG,
      EditorSettingFocus::Velocity => velocity_bg = FOCUSED_ROW_BG,
      EditorSettingFocus::Step => step_bg = FOCUSED_ROW_BG,
      EditorSettingFocus::Instrument => instr_bg = FOCUSED_ROW_BG,
    }
  }

  let widths = vec![
    Constraint::Length(5),
    Constraint::Length(11),
    Constraint::Length(13),
    Constraint::Length(9),
    Constraint::Length(8 + editing_instr.len() as u16),
  ];
  let rows = vec![
    Row::new(vec![
      Cell::from("Note").style(Style::default().bold()),
      Cell::from(format!("{:2}/{}", instr_ix, note.instrument_name)).column_span(4),
    ]),
    Row::new(vec![
      Cell::from("Edit").style(Style::default().bold()),
      Cell::from(format!("(octave {:2})", editor_settings.octave.0)).bg(octave_bg),
      Cell::from(format!("(velocity {:2})", editor_settings.velocity.0)).bg(velocity_bg),
      Cell::from(format!("(step {:2})", editor_settings.step)).bg(step_bg),
      Cell::from(format!("(instr {})", editing_instr)).bg(instr_bg),
    ]),
  ];
  let table = Table::new(rows, widths).column_spacing(1);
  frame.render_widget(table, area);

  let cursor_pos = match focused_setting {
    Some(EditorSettingFocus::Octave) => Position { x: 15, y: 1 },
    Some(EditorSettingFocus::Velocity) => Position { x: 29, y: 1 },
    Some(EditorSettingFocus::Step) => Position { x: 39, y: 1 },
    Some(EditorSettingFocus::Instrument) => Position { x: 50, y: 1 },
    None => return,
  };
  let cursor_pos = Position {
    x: area.x.saturating_add(cursor_pos.x),
    y: area.y.saturating_add(cursor_pos.y),
  };
  frame.set_cursor_position(cursor_pos);
}

pub fn draw_pattern_panel(
  frame: &mut Frame,
  mode: &UIMode,
  state: &AppState,
  is_active: bool,
  pattern_scroll_state: &mut ScrollViewState,
  area: Rect,
) -> Size {
  let [pattern_area, details_area] = Layout::default()
    .direction(Direction::Vertical)
    .constraints([Constraint::Min(0), Constraint::Length(2)])
    .areas(area);

  let current_pattern_title = state
    .sequence()
    .titles
    .get(state.sequence().focus_index)
    .expect("Sequence focus index is out of bounds");
  let current_pattern = state
    .patterns()
    .iter()
    .find(|p| p.title == *current_pattern_title)
    .unwrap_or_else(|| panic!("Pattern not found: {}", current_pattern_title));

  let panel_block = TitleBlock::new()
    .title(current_pattern_title.clone())
    .title_style(TITLE_STYLE);
  let inner_area = panel_block.inner(pattern_area);

  let [track_names_area, notes_area] = Layout::default()
    .direction(Direction::Vertical)
    .constraints([Constraint::Length(1), Constraint::Min(0)])
    .areas(inner_area);

  frame.render_widget(panel_block, pattern_area);

  let num_tracks = state.track_titles().len();
  let content_width = track_start_offset(num_tracks).saturating_sub(1) as u16;
  let content_height = current_pattern.num_rows.get() as u16;
  let content_size = Size::new(content_width, content_height);
  let viewport_size = scrollable_viewport_size(notes_area, content_size);
  let mut scroll_view =
    ScrollView::new(content_size).scrollbars_visibility(ScrollbarVisibility::Automatic);

  scroll_view.render_widget(default_block(), rect_from_origin(viewport_size));

  let focused_row_area = Rect {
    x: 0,
    y: state.focus.row_index as u16,
    width: content_width,
    height: 1,
  };
  let focused_row_style = if is_active {
    BEHIND_FOCUSED_ROW_STYLE
  } else {
    BEHIND_INACTIVE_FOCUSED_ROW_STYLE
  };
  scroll_view.render_widget(Block::default().style(focused_row_style), focused_row_area);

  let track_activity = if is_active {
    TrackActivity::Active
  } else {
    TrackActivity::Inactive
  };
  let editing_target = (is_active && matches!(mode, UIMode::EditPatternElement))
    .then(|| state.pattern_element_target());
  draw_tracks(
    current_pattern,
    state.track_titles(),
    &mut scroll_view,
    focused_row_area,
    track_activity,
    editing_target,
    state.pattern_selection(),
  );

  frame.render_stateful_widget(scroll_view, notes_area, pattern_scroll_state);

  let scroll_offset = pattern_scroll_state.offset();
  draw_track_names(
    frame,
    track_names_area,
    scroll_offset.x,
    state.track_titles(),
    content_width,
  );

  let focus_position = pattern_focus_position(state);
  if is_active && is_focus_visible(focus_position, scroll_offset, viewport_size) {
    let cursor_pos = get_absolute_position(notes_area, scroll_offset, focus_position);
    frame.set_cursor_position(cursor_pos);
  }
  let current_note = current_pattern.get_note(state.focus.row_index, state.focus.track_index);
  let current_instrument = current_note
    .clone()
    .and_then(|note| state.instruments().get_name(note.instrument))
    .map(|name| name.0)
    .unwrap_or("-".to_string());
  let note_info = NoteInfo {
    note: current_note,
    instrument_name: current_instrument,
  };
  let editor_instrument_name = state
    .instruments()
    .get_name(state.editor_settings.instrument)
    .map(|name| name.0)
    .unwrap_or("-".to_string());
  let focused_setting = match mode {
    UIMode::EditSetting(setting) => Some(*setting),
    _ => None,
  };

  draw_pattern_details(
    frame,
    note_info,
    state.editor_settings,
    &editor_instrument_name,
    focused_setting,
    details_area,
  );

  viewport_size
}

#[cfg(test)]
mod tests {
  use std::num::NonZero;

  use ratatui::Terminal;
  use ratatui::backend::TestBackend;
  use ratatui::buffer::Buffer;
  use ratatui::style::{Color, Modifier};

  use super::*;
  use crate::state::pattern::{Effect, PatternPosition, Slot, SongEffect, Track, TrackColumn};
  use crate::ui::render::style::{
    INACTIVE_FOCUSED_ROW_BG, PANEL_AREA_BG, PATTERN_SELECTION_STYLE, SELECTED_FOCUSED_ROW_STYLE,
    SELECTED_INACTIVE_FOCUSED_ROW_STYLE,
  };
  use crate::utils::TwoDigits;

  fn selection_state() -> AppState {
    let mut state = crate::state::test_state();
    state.test_patterns_mut()[0].num_rows = NonZero::new(12).unwrap();
    for title in ["Track 2", "Track 3", "Track 4"] {
      state.test_track_titles_mut().push(title.to_owned());
    }
    state.focus.row_index = 3;
    state.focus.track_index = 1;
    state.focus.track_column = TrackColumn::Velocity;
    state.set_pattern_selection(PatternPosition {
      row_index: 0,
      track_index: 0,
    });
    state
  }

  fn render_pattern(
    terminal: &mut Terminal<TestBackend>,
    state: &AppState,
    mode: &UIMode,
    scroll: &mut ScrollViewState,
  ) {
    let active = matches!(mode, UIMode::EditPattern | UIMode::EditPatternElement);
    terminal
      .draw(|frame| {
        draw_pattern_panel(frame, mode, state, active, scroll, frame.area());
      })
      .unwrap();
  }

  fn fill_tracks_with_notes_and_effects(state: &mut AppState) {
    let pattern = &mut state.test_patterns_mut()[0];
    let mut note = pattern.get_note(0, 0).unwrap();
    note.effect = Some(Effect::Song(SongEffect::SetTempo(
      TwoDigits::new(25).unwrap(),
    )));
    pattern.tracks = (0..4)
      .map(|_| Track {
        notes: vec![Some(Slot::Note(note.clone())); pattern.num_rows.get()],
      })
      .collect();
  }

  fn assert_background(buffer: &Buffer, x: u16, y: u16, background: Color) {
    let cell = &buffer[(x, y)];
    assert_eq!(cell.bg, background, "at ({x}, {y})");
    assert!(
      !cell.modifier.contains(Modifier::UNDERLINED),
      "at ({x}, {y})"
    );
  }

  #[test]
  fn selection_highlights_whole_tracks_and_inclusive_rows() {
    let state = selection_state();
    let mut terminal = Terminal::new(TestBackend::new(65, 12)).unwrap();
    let mut scroll = ScrollViewState::default();
    render_pattern(&mut terminal, &state, &UIMode::EditPattern, &mut scroll);

    let buffer = terminal.backend().buffer();
    // The title and track names occupy two rows; tracks are 15 cells plus a spacer.
    for x in [0, 3, 4, 8, 12, 14, 16, 20, 24, 28, 30] {
      assert_background(buffer, x, 3, PATTERN_SELECTION_STYLE.bg.unwrap());
    }
    assert_eq!(buffer[(0, 2)].symbol(), "C");
    assert_background(buffer, 0, 2, PATTERN_SELECTION_STYLE.bg.unwrap());
    assert_eq!(buffer[(32, 3)].bg, PANEL_AREA_BG);
    assert_eq!(buffer[(0, 6)].bg, PANEL_AREA_BG);
    assert_ne!(buffer[(15, 3)].bg, PATTERN_SELECTION_STYLE.bg.unwrap());
    assert!(!buffer[(32, 3)].modifier.contains(Modifier::UNDERLINED));
    assert!(!buffer[(15, 3)].modifier.contains(Modifier::UNDERLINED));
    assert!(!buffer[(0, 6)].modifier.contains(Modifier::UNDERLINED));
    assert!(!buffer[(0, 1)].modifier.contains(Modifier::UNDERLINED));
  }

  #[test]
  fn selected_focused_row_and_cursor_reflect_panel_activity() {
    let mut state = selection_state();
    fill_tracks_with_notes_and_effects(&mut state);
    for (mode, active, selected_focus_bg) in [
      (
        UIMode::EditPattern,
        true,
        SELECTED_FOCUSED_ROW_STYLE.bg.unwrap(),
      ),
      (
        UIMode::EditPatternElement,
        true,
        SELECTED_FOCUSED_ROW_STYLE.bg.unwrap(),
      ),
      (
        UIMode::EditSequence,
        false,
        SELECTED_INACTIVE_FOCUSED_ROW_STYLE.bg.unwrap(),
      ),
    ] {
      let mut terminal = Terminal::new(TestBackend::new(65, 12)).unwrap();
      let mut scroll = ScrollViewState::default();
      render_pattern(&mut terminal, &state, &mode, &mut scroll);
      let backend = terminal.backend();
      let buffer = backend.buffer();
      for x in [0, 3, 4, 8, 12, 14, 16, 20, 24, 28, 30] {
        assert_eq!(buffer[(x, 5)].bg, selected_focus_bg);
        assert_eq!(
          buffer[(x, 5)].modifier.contains(Modifier::UNDERLINED),
          mode == UIMode::EditPatternElement && (x == 8 || x == 24)
        );
      }
      assert_eq!(
        buffer[(32, 5)].bg,
        if active {
          FOCUSED_ROW_BG
        } else {
          INACTIVE_FOCUSED_ROW_BG
        }
      );
      assert_eq!(backend.cursor_visible(), active);
      if active {
        assert_eq!(backend.cursor_position(), Position::new(24, 5));
      }
    }
  }

  #[test]
  fn clearing_selection_restores_unselected_background() {
    let mut state = selection_state();
    let mut terminal = Terminal::new(TestBackend::new(65, 12)).unwrap();
    let mut scroll = ScrollViewState::default();
    render_pattern(&mut terminal, &state, &UIMode::EditPattern, &mut scroll);
    assert_background(
      terminal.backend().buffer(),
      0,
      3,
      PATTERN_SELECTION_STYLE.bg.unwrap(),
    );
    state.clear_pattern_selection();
    render_pattern(&mut terminal, &state, &UIMode::EditPattern, &mut scroll);
    assert_background(terminal.backend().buffer(), 0, 3, PANEL_AREA_BG);
    assert_background(terminal.backend().buffer(), 0, 5, FOCUSED_ROW_BG);
  }

  #[test]
  fn selection_tracks_scrolled_content_and_cursor_in_reverse_direction() {
    let mut state = selection_state();
    state.focus.row_index = 4;
    state.focus.track_index = 2;
    state.focus.track_column = TrackColumn::Effect;
    state.set_pattern_selection(PatternPosition {
      row_index: 6,
      track_index: 1,
    });

    let mut terminal = Terminal::new(TestBackend::new(35, 10)).unwrap();
    let mut scroll = ScrollViewState::with_offset(Position::new(16, 2));
    render_pattern(&mut terminal, &state, &UIMode::EditPattern, &mut scroll);

    assert_eq!(scroll.offset(), Position::new(16, 2));
    let backend = terminal.backend();
    let buffer = backend.buffer();
    for x in [0, 14, 16, 30] {
      assert_background(buffer, x, 5, PATTERN_SELECTION_STYLE.bg.unwrap());
      assert_background(buffer, x, 4, SELECTED_FOCUSED_ROW_STYLE.bg.unwrap());
      assert_background(buffer, x, 6, PATTERN_SELECTION_STYLE.bg.unwrap());
      assert!(!buffer[(x, 3)].modifier.contains(Modifier::UNDERLINED));
    }
    assert!(!buffer[(15, 5)].modifier.contains(Modifier::UNDERLINED));
    assert!(backend.cursor_visible());
    assert_eq!(backend.cursor_position(), Position::new(28, 4));
  }

  #[test]
  fn editing_marks_each_target_column_without_losing_selection_or_cursor() {
    for (column, offset, width) in [
      (TrackColumn::Note, 0, 3),
      (TrackColumn::Instrument, 4, 2),
      (TrackColumn::Velocity, 8, 2),
      (TrackColumn::Effect, 12, 3),
    ] {
      let mut state = selection_state();
      fill_tracks_with_notes_and_effects(&mut state);
      state.focus.track_column = column;
      let mut terminal = Terminal::new(TestBackend::new(65, 12)).unwrap();
      let mut scroll = ScrollViewState::default();
      render_pattern(
        &mut terminal,
        &state,
        &UIMode::EditPatternElement,
        &mut scroll,
      );

      let backend = terminal.backend();
      let buffer = backend.buffer();
      for y in 2..=5 {
        for x in 0..31 {
          let within_column = x % 16 >= offset && x % 16 < offset + width && x != 15;
          assert_eq!(
            buffer[(x, y)].modifier.contains(Modifier::UNDERLINED),
            within_column,
            "{column:?} at ({x}, {y})"
          );
        }
      }
      assert_eq!(buffer[(offset, 3)].bg, PATTERN_SELECTION_STYLE.bg.unwrap());
      assert!(backend.cursor_visible());
      assert_eq!(backend.cursor_position(), Position::new(16 + offset, 5));
    }
  }

  #[test]
  fn editing_target_follows_scrolling_and_reverse_selection() {
    let mut state = selection_state();
    fill_tracks_with_notes_and_effects(&mut state);
    state.focus.row_index = 4;
    state.focus.track_index = 2;
    state.focus.track_column = TrackColumn::Effect;
    state.set_pattern_selection(PatternPosition {
      row_index: 6,
      track_index: 1,
    });
    let mut terminal = Terminal::new(TestBackend::new(35, 10)).unwrap();
    let mut scroll = ScrollViewState::with_offset(Position::new(16, 2));
    render_pattern(
      &mut terminal,
      &state,
      &UIMode::EditPatternElement,
      &mut scroll,
    );
    let backend = terminal.backend();
    let buffer = backend.buffer();
    for y in 4..=6 {
      for x in [12, 13, 14, 28, 29, 30] {
        assert!(buffer[(x, y)].modifier.contains(Modifier::UNDERLINED));
      }
      assert!(!buffer[(11, y)].modifier.contains(Modifier::UNDERLINED));
    }
    assert!(!buffer[(12, 3)].modifier.contains(Modifier::UNDERLINED));
    assert_eq!(buffer[(12, 5)].bg, PATTERN_SELECTION_STYLE.bg.unwrap());
    assert_eq!(backend.cursor_position(), Position::new(28, 4));
  }

  #[test]
  fn single_slot_editing_and_inactive_panel_keep_their_styles() {
    let mut state = selection_state();
    fill_tracks_with_notes_and_effects(&mut state);
    state.clear_pattern_selection();
    let mut terminal = Terminal::new(TestBackend::new(65, 12)).unwrap();
    let mut scroll = ScrollViewState::default();
    render_pattern(
      &mut terminal,
      &state,
      &UIMode::EditPatternElement,
      &mut scroll,
    );
    let buffer = terminal.backend().buffer();
    assert!(buffer[(24, 5)].modifier.contains(Modifier::UNDERLINED));
    assert!(!buffer[(24, 4)].modifier.contains(Modifier::UNDERLINED));
    assert_eq!(buffer[(24, 5)].bg, FOCUSED_ROW_BG);

    state.set_pattern_selection(PatternPosition {
      row_index: 0,
      track_index: 0,
    });
    terminal
      .draw(|frame| {
        draw_pattern_panel(
          frame,
          &UIMode::EditPatternElement,
          &state,
          false,
          &mut scroll,
          frame.area(),
        );
      })
      .unwrap();
    let backend = terminal.backend();
    assert!(!backend.cursor_visible());
    assert_background(
      backend.buffer(),
      24,
      5,
      SELECTED_INACTIVE_FOCUSED_ROW_STYLE.bg.unwrap(),
    );
    assert_background(backend.buffer(), 8, 3, PATTERN_SELECTION_STYLE.bg.unwrap());
  }

  #[test]
  fn editing_underlines_only_existing_elements_in_selected_slots() {
    let mut state = selection_state();
    let pattern = &mut state.test_patterns_mut()[0];
    let note = pattern.get_note(0, 0).unwrap();
    let effect = Effect::Song(SongEffect::SetTempo(TwoDigits::new(25).unwrap()));
    let mut note_with_effect = note.clone();
    note_with_effect.effect = Some(effect);
    pattern.tracks = vec![
      Track {
        notes: vec![
          Some(Slot::Note(note.clone())),
          Some(Slot::Note(note_with_effect.clone())),
          Some(Slot::OnlyEffect(effect)),
          None,
        ],
      },
      Track {
        notes: vec![
          Some(Slot::Note(note_with_effect)),
          Some(Slot::OnlyEffect(effect)),
          None,
          Some(Slot::Note(note)),
        ],
      },
    ];

    for (column, offset, width, expected) in [
      (
        TrackColumn::Note,
        0,
        3,
        [[true, true, false, false], [true, false, false, true]],
      ),
      (
        TrackColumn::Instrument,
        4,
        2,
        [[true, true, false, false], [true, false, false, true]],
      ),
      (
        TrackColumn::Velocity,
        8,
        2,
        [[true, true, false, false], [true, false, false, true]],
      ),
      (
        TrackColumn::Effect,
        12,
        3,
        [[false, true, true, false], [true, true, false, false]],
      ),
    ] {
      state.focus.track_column = column;
      let mut terminal = Terminal::new(TestBackend::new(65, 12)).unwrap();
      let mut scroll = ScrollViewState::default();
      render_pattern(
        &mut terminal,
        &state,
        &UIMode::EditPatternElement,
        &mut scroll,
      );
      let buffer = terminal.backend().buffer();
      for (track, rows) in expected.iter().enumerate() {
        for (row, &underlined) in rows.iter().enumerate() {
          for x in offset..offset + width {
            assert_eq!(
              buffer[(track as u16 * 16 + x, row as u16 + 2)]
                .modifier
                .contains(Modifier::UNDERLINED),
              underlined,
              "{column:?}, track {track}, row {row}, offset {x}"
            );
          }
        }
      }
    }
  }

  #[test]
  fn empty_focused_slot_is_not_underlined_and_keeps_cursor() {
    let mut state = selection_state();
    state.clear_pattern_selection();
    let mut terminal = Terminal::new(TestBackend::new(65, 12)).unwrap();
    let mut scroll = ScrollViewState::default();
    render_pattern(
      &mut terminal,
      &state,
      &UIMode::EditPatternElement,
      &mut scroll,
    );
    let backend = terminal.backend();
    assert!(
      !backend.buffer()[(24, 5)]
        .modifier
        .contains(Modifier::UNDERLINED)
    );
    assert!(backend.cursor_visible());
    assert_eq!(backend.cursor_position(), Position::new(24, 5));
  }
}
