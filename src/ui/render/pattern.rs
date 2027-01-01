use std::num::NonZeroUsize;

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Position, Rect, Size};
use ratatui::style::{Style, Stylize};
use ratatui::widgets::{Block, Cell, Clear, Paragraph, Row, Table};
use tui_scrollview::{ScrollView, ScrollViewState, ScrollbarVisibility};

use crate::state::editor_settings::{EditorSettingFocus, EditorSettings};
use crate::state::pattern::{Note, Pattern};
use crate::state::*;
use crate::ui::common::{UIMode, get_absolute_position, rect_from_origin};
use crate::ui::render::style::{
  BEHIND_FOCUSED_ROW_STYLE, BEHIND_INACTIVE_FOCUSED_ROW_STYLE, FOCUSED_ROW_BG, ROW_NUMBER_STYLE,
  SUB_TITLE_BG, TITLE_STYLE, default_block,
};
use crate::ui::render::track::{
  TRACK_COLUMN_WIDTH, TrackActivity, draw_pattern_preview, draw_track_names, draw_tracks,
  track_column_offset, track_start_offset,
};
use crate::ui::widgets::title_block::TitleBlock;

/// Maximum number of preceding pattern rows shown in otherwise unused space.
/// Set to zero to disable the preceding pattern preview.
const MAX_PREVIOUS_PATTERN_ROWS: usize = 4;
const ROW_NUMBER_WIDTH: u16 = 3;

struct NoteInfo {
  note: Option<Note>,
  instrument_name: String,
}

/// A contiguous range of an adjacent patterns displayed in spare viewport space.
///
/// Previous previews show the pattern's tail, while succeeding previews start
/// at row zero.
struct PatternPreview<'a> {
  /// The pattern being previewed.
  pattern: &'a Pattern,
  /// Zero-based index of the first pattern row to draw.
  first_row: usize,
  /// Number of pattern rows to draw, excluding the separator.
  rows: u16,
}

fn preview_height_with_separator(preview: Option<&PatternPreview<'_>>) -> u16 {
  preview.map_or(0, |preview| preview.rows + 1)
}

/// Allocate spare rows to the next pattern, then the previous pattern, then later
/// patterns. Each nonempty preview also consumes one separator row.
fn allocate_preview_rows(
  available_rows: u16,
  previous_length: Option<NonZeroUsize>,
  succeeding_lengths: &[NonZeroUsize],
  previous_limit: usize,
) -> (u16, Vec<u16>) {
  let mut remaining = available_rows;
  let mut succeeding_rows = Vec::new();
  let mut succeeding_lengths = succeeding_lengths.iter();

  if remaining >= 2
    && let Some(length) = succeeding_lengths.next()
  {
    let rows = length.get().min((remaining - 1) as usize) as u16;
    succeeding_rows.push(rows);
    remaining -= rows + 1;
  }

  let previous_rows = previous_length
    .map_or(0, NonZeroUsize::get)
    .min(previous_limit)
    .min(remaining.saturating_sub(1) as usize) as u16;
  if previous_rows > 0 {
    remaining -= previous_rows + 1;
  }

  for length in succeeding_lengths {
    if remaining < 2 {
      break;
    }
    let rows = length.get().min((remaining - 1) as usize) as u16;
    succeeding_rows.push(rows);
    remaining -= rows + 1;
  }

  (previous_rows, succeeding_rows)
}

/// Resolve preview ranges for song entries; pool entries are never previewed.
fn pattern_previews(
  state: &AppState,
  available_rows: u16,
  previous_limit: usize,
) -> (Option<PatternPreview<'_>>, Vec<PatternPreview<'_>>) {
  let sequence = state.sequence();
  if sequence.focus_index > sequence.end_of_song {
    return (None, Vec::new());
  }
  let pattern_at = |index: usize| {
    let title = &sequence.titles[index];
    state
      .patterns()
      .iter()
      .find(|pattern| pattern.title == *title)
      .unwrap_or_else(|| panic!("Pattern not found: {title}"))
  };
  let previous_pattern = sequence.focus_index.checked_sub(1).map(pattern_at);
  let succeeding_indices = sequence.focus_index + 1..=sequence.end_of_song;
  let succeeding_lengths: Vec<_> = succeeding_indices
    .clone()
    .take(available_rows as usize / 2)
    .map(|index| pattern_at(index).num_rows)
    .collect();
  let (previous_rows, succeeding_rows) = allocate_preview_rows(
    available_rows,
    previous_pattern.map(|pattern| pattern.num_rows),
    &succeeding_lengths,
    previous_limit,
  );
  let previous = previous_pattern.and_then(|pattern| {
    (previous_rows > 0).then_some(PatternPreview {
      pattern,
      first_row: pattern.num_rows.get() - previous_rows as usize,
      rows: previous_rows,
    })
  });
  let next = succeeding_indices
    .zip(succeeding_rows)
    .map(|(index, rows)| PatternPreview {
      pattern: pattern_at(index),
      first_row: 0,
      rows,
    })
    .collect();
  (previous, next)
}

fn draw_preview_separator(frame: &mut Frame, area: Rect) {
  frame.render_widget(Clear, area);
  frame.render_widget(default_block(), area);
}

/// Number only visible current-pattern rows, excluding previews and scrollbars.
///
/// `first_row` is the vertical scroll offset; `current_notes_area` accounts for
/// any preceding preview, while `viewport_height` excludes the scrollbar.
fn draw_row_numbers(
  frame: &mut Frame,
  gutter: Rect,
  current_notes_area: Rect,
  viewport_height: u16,
  content_height: u16,
  first_row: u16,
) {
  let area = Rect::new(
    gutter.x,
    current_notes_area.y,
    gutter.width,
    viewport_height.min(content_height.saturating_sub(first_row)),
  );
  for y in 0..area.height {
    let number = usize::from(first_row) + usize::from(y) + 1;
    let label = if number <= 99 {
      format!("{number:>2} ")
    } else {
      " — ".to_owned()
    };
    frame.render_widget(
      Paragraph::new(label).style(ROW_NUMBER_STYLE),
      Rect::new(area.x, area.y + y, area.width, 1),
    );
  }
}

fn draw_pattern_previews(
  frame: &mut Frame,
  previews: (Option<PatternPreview<'_>>, Vec<PatternPreview<'_>>),
  notes_area: Rect,
  viewport_size: Size,
  content_size: Size,
  track_count: usize,
  horizontal_offset: u16,
) {
  let (previous, next) = previews;
  let previous_height = preview_height_with_separator(previous.as_ref());
  if let Some(preview) = previous {
    draw_pattern_preview(
      frame,
      preview.pattern,
      track_count,
      preview.first_row,
      Rect::new(
        notes_area.x,
        notes_area.y,
        viewport_size.width,
        preview.rows,
      ),
      content_size.width,
      horizontal_offset,
    );
    draw_preview_separator(
      frame,
      Rect::new(
        notes_area.x,
        notes_area.y.saturating_add(preview.rows),
        viewport_size.width,
        1,
      ),
    );
  }

  let mut preview_y = notes_area
    .y
    .saturating_add(previous_height)
    .saturating_add(content_size.height);
  for preview in next {
    draw_preview_separator(
      frame,
      Rect::new(notes_area.x, preview_y, viewport_size.width, 1),
    );
    preview_y = preview_y.saturating_add(1);
    draw_pattern_preview(
      frame,
      preview.pattern,
      track_count,
      preview.first_row,
      Rect::new(notes_area.x, preview_y, viewport_size.width, preview.rows),
      content_size.width,
      horizontal_offset,
    );
    preview_y = preview_y.saturating_add(preview.rows);
  }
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
) -> Option<Position> {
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
    None => return None,
  };
  let cursor_pos = Position {
    x: area.x.saturating_add(cursor_pos.x),
    y: area.y.saturating_add(cursor_pos.y),
  };
  Some(cursor_pos)
}

pub fn draw_pattern_panel(
  frame: &mut Frame,
  mode: &UIMode,
  state: &AppState,
  is_active: bool,
  pattern_scroll_state: &mut ScrollViewState,
  area: Rect,
) -> (Size, Option<Position>) {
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

  let [row_numbers_area, tracks_area] = Layout::default()
    .direction(Direction::Horizontal)
    .constraints([Constraint::Length(ROW_NUMBER_WIDTH), Constraint::Min(0)])
    .areas(inner_area);
  let [track_names_area, notes_area] = Layout::default()
    .direction(Direction::Vertical)
    .constraints([Constraint::Length(1), Constraint::Min(0)])
    .areas(tracks_area);

  frame.render_widget(panel_block, pattern_area);
  frame.render_widget(default_block(), row_numbers_area);

  let num_tracks = state.track_titles().len();
  let content_width = track_start_offset(num_tracks).saturating_sub(1) as u16;
  let content_height = current_pattern.num_rows.get() as u16;
  let content_size = Size::new(content_width, content_height);
  let viewport_size = scrollable_viewport_size(notes_area, content_size);
  let previews = pattern_previews(
    state,
    viewport_size.height.saturating_sub(content_height),
    MAX_PREVIOUS_PATTERN_ROWS,
  );
  let previous_height = preview_height_with_separator(previews.0.as_ref());
  let current_notes_area = Rect::new(
    notes_area.x,
    notes_area.y.saturating_add(previous_height),
    notes_area.width,
    notes_area.height.saturating_sub(previous_height),
  );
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

  frame.render_stateful_widget(scroll_view, current_notes_area, pattern_scroll_state);

  let scroll_offset = pattern_scroll_state.offset();
  draw_row_numbers(
    frame,
    row_numbers_area,
    current_notes_area,
    viewport_size.height,
    content_height,
    scroll_offset.y,
  );
  draw_pattern_previews(
    frame,
    previews,
    notes_area,
    viewport_size,
    content_size,
    num_tracks,
    scroll_offset.x,
  );
  draw_track_names(
    frame,
    track_names_area,
    scroll_offset.x,
    state.track_titles(),
    content_width,
  );

  let focus_position = pattern_focus_position(state);
  let pattern_cursor = (is_active
    && is_focus_visible(focus_position, scroll_offset, viewport_size))
  .then(|| get_absolute_position(current_notes_area, scroll_offset, focus_position));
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

  let details_cursor = draw_pattern_details(
    frame,
    note_info,
    state.editor_settings,
    &editor_instrument_name,
    focused_setting,
    details_area,
  );

  (viewport_size, details_cursor.or(pattern_cursor))
}

#[cfg(test)]
mod tests {
  use std::num::NonZero;

  use ratatui::Terminal;
  use ratatui::backend::TestBackend;
  use ratatui::buffer::Buffer;
  use ratatui::style::{Color, Modifier};

  use super::*;
  use crate::state::pattern::{
    Effect, PatternPosition, Semitone, Slot, SongEffect, Track, TrackColumn, Velocity,
  };
  use crate::ui::render::style::{
    BEAT_ROW_STYLE, DEFAULT_BG, INACTIVE_FOCUSED_ROW_BG, PANEL_AREA_BG, PATTERN_PREVIEW_STYLE,
    PATTERN_SELECTION_STYLE, SELECTED_FOCUSED_ROW_STYLE, SELECTED_INACTIVE_FOCUSED_ROW_STYLE,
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
        let (_, cursor) = draw_pattern_panel(frame, mode, state, active, scroll, frame.area());
        if let Some(cursor) = cursor {
          frame.set_cursor_position(cursor);
        }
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

  fn assert_number_gutter(buffer: &Buffer, y: u16, symbols: [&str; 3]) {
    for (x, symbol) in symbols.into_iter().enumerate() {
      let x = x as u16;
      assert_eq!(buffer[(x, y)].symbol(), symbol, "at ({x}, {y})");
      assert_background(buffer, x, y, DEFAULT_BG);
    }
  }

  fn preview_state() -> AppState {
    let mut state = crate::state::test_state();
    let template = state.get_current_pattern().clone();
    let note = template.get_note(0, 0).unwrap();
    for (title, semitones) in [
      ("Previous", vec![0, 1, 2, 3, 4]),
      ("Current", vec![5, 6]),
      ("Next", vec![7, 8]),
      ("Later", vec![9, 10]),
      ("Pool", vec![11]),
    ] {
      let mut pattern = template.clone();
      pattern.title = title.to_owned();
      pattern.num_rows = NonZero::new(semitones.len()).unwrap();
      let notes = semitones
        .into_iter()
        .map(|semitone| {
          let mut note = note.clone();
          note.semitone = Semitone(semitone);
          Some(Slot::Note(note))
        })
        .collect();
      pattern.tracks = vec![Track { notes }];
      pattern.tracks.push(pattern.tracks[0].clone());
      state.test_patterns_mut().push(pattern);
    }
    state.test_track_titles_mut().push("Track 2".to_owned());
    let sequence = state.test_sequence_mut();
    sequence.titles = nonempty::NonEmpty::from_vec(
      ["Previous", "Current", "Next", "Later", "Pool"]
        .into_iter()
        .map(str::to_owned)
        .collect(),
    )
    .unwrap();
    sequence.focus_index = 1;
    sequence.end_of_song = 3;
    state
  }

  #[test]
  fn row_numbers_follow_vertical_and_horizontal_scrolling() {
    let mut state = selection_state();
    state.test_patterns_mut()[0].num_rows = NonZero::new(105).unwrap();
    state.focus.row_index = 98;
    let mut terminal = Terminal::new(TestBackend::new(38, 10)).unwrap();
    let mut scroll = ScrollViewState::with_offset(Position::new(16, 97));
    render_pattern(&mut terminal, &state, &UIMode::EditPattern, &mut scroll);

    let buffer = terminal.backend().buffer();
    assert_eq!(scroll.offset(), Position::new(16, 97));
    // The viewport starts at row 98 and crosses the two-digit limit.
    for (y, left, right) in [(2, "9", "8"), (3, "9", "9"), (4, " ", "—"), (5, " ", "—")] {
      assert_number_gutter(buffer, y, [left, right, " "]);
      for x in 0..3 {
        assert_eq!(buffer[(x, y)].fg, ROW_NUMBER_STYLE.fg.unwrap());
      }
    }
  }

  #[test]
  fn row_numbers_are_hidden_in_pattern_previews() {
    let state = preview_state();
    let mut terminal = Terminal::new(TestBackend::new(43, 17)).unwrap();
    let mut scroll = ScrollViewState::default();
    render_pattern(&mut terminal, &state, &UIMode::EditPattern, &mut scroll);

    let buffer = terminal.backend().buffer();
    // Previous and succeeding previews, including their separators, leave the gutter empty.
    for y in [2, 3, 4, 5, 6, 9, 10, 11, 12, 13, 14] {
      assert_number_gutter(buffer, y, [" ", " ", " "]);
    }
    for (y, number) in [(7, "1"), (8, "2")] {
      assert_number_gutter(buffer, y, [" ", number, " "]);
    }
  }

  #[test]
  fn previews_respect_previous_row_limit() {
    let state = preview_state();
    let (previous, next) = pattern_previews(&state, 11, 4);
    let previous = previous.unwrap();
    assert_eq!(
      (
        previous.pattern.title.as_str(),
        previous.first_row,
        previous.rows
      ),
      ("Previous", 1, 4)
    );
    assert_eq!(
      next
        .iter()
        .map(|preview| (preview.pattern.title.as_str(), preview.rows))
        .collect::<Vec<_>>(),
      vec![("Next", 2), ("Later", 2)]
    );

    let (previous, next) = pattern_previews(&state, 5, 0);
    assert!(previous.is_none());
    assert_eq!(
      next.iter().map(|preview| preview.rows).collect::<Vec<_>>(),
      vec![2, 1]
    );
  }

  #[test]
  fn preview_requires_room_for_a_row_and_separator() {
    let state = preview_state();
    let (previous, next) = pattern_previews(&state, 2, 4);
    assert!(previous.is_none());
    assert_eq!((next[0].pattern.title.as_str(), next[0].rows), ("Next", 1));
    for available in [0, 1] {
      let (previous, next) = pattern_previews(&state, available, 4);
      assert!(previous.is_none() && next.is_empty());
      let (previous, next) = pattern_previews(&state, available, 0);
      assert!(previous.is_none() && next.is_empty());
    }
  }

  #[test]
  fn previews_do_not_cross_the_song_boundaries() {
    let mut state = preview_state();
    state.test_sequence_mut().focus_index = 3;
    let (previous, next) = pattern_previews(&state, 10, 4);
    assert_eq!(previous.unwrap().pattern.title, "Next");
    assert!(next.is_empty());
    state.test_sequence_mut().focus_index = 4;
    let (previous, next) = pattern_previews(&state, 10, 4);
    assert!(previous.is_none() && next.is_empty());
    state.test_sequence_mut().focus_index = 0;
    assert!(pattern_previews(&state, 10, 4).0.is_none());
  }

  #[test]
  fn preview_space_prioritizes_next_then_previous_then_later_patterns() {
    let previous_length = NonZero::new(5);
    let succeeding_lengths = [NonZero::new(2).unwrap(), NonZero::new(2).unwrap()];
    // Available space includes one separator row for each preview.
    for (available, previous_rows, next_rows) in [
      (2, 0, vec![1]),
      (3, 0, vec![2]),
      (4, 0, vec![2]),
      (5, 1, vec![2]),
      (8, 4, vec![2]),
      (9, 4, vec![2]),
      (10, 4, vec![2, 1]),
      (11, 4, vec![2, 2]),
    ] {
      let (previous, next) =
        allocate_preview_rows(available, previous_length, &succeeding_lengths, 4);
      assert_eq!(previous, previous_rows, "available: {available}");
      assert_eq!(next, next_rows, "available: {available}");
    }
  }

  #[test]
  fn preview_allocation_handles_missing_neighbors_and_zero_limit() {
    let previous = NonZero::new(5);
    let succeeding = [NonZero::new(2).unwrap(), NonZero::new(3).unwrap()];
    assert_eq!(
      allocate_preview_rows(6, None, &succeeding, 4),
      (0, vec![2, 2])
    );
    assert_eq!(allocate_preview_rows(6, previous, &[], 4), (4, vec![]));
    assert_eq!(
      allocate_preview_rows(6, previous, &succeeding, 0),
      (0, vec![2, 2])
    );
  }

  #[test]
  fn limited_viewport_renders_next_pattern_before_previous() {
    let state = preview_state();
    let mut terminal = Terminal::new(TestBackend::new(43, 9)).unwrap();
    let mut scroll = ScrollViewState::default();
    render_pattern(&mut terminal, &state, &UIMode::EditPattern, &mut scroll);

    let backend = terminal.backend();
    let buffer = backend.buffer();
    assert_eq!(buffer[(3, 2)].symbol(), "F");
    assert_eq!(buffer[(3, 4)].symbol(), " ");
    assert_eq!(buffer[(3, 5)].symbol(), "G");
    assert_eq!(buffer[(3, 6)].symbol(), "G");
    assert_eq!(buffer[(3, 5)].fg, PATTERN_PREVIEW_STYLE.fg.unwrap());
    assert_eq!(backend.cursor_position(), Position::new(7, 2));
  }

  #[test]
  fn preview_rows_are_grey_and_do_not_change_focus_or_selection() {
    let mut state = preview_state();
    state.set_pattern_selection(PatternPosition {
      row_index: 1,
      track_index: 0,
    });
    let mut terminal = Terminal::new(TestBackend::new(43, 17)).unwrap();
    let mut scroll = ScrollViewState::default();
    render_pattern(
      &mut terminal,
      &state,
      &UIMode::EditPatternElement,
      &mut scroll,
    );
    let backend = terminal.backend();
    let buffer = backend.buffer();
    for (y, symbol) in [
      (2, "C"),
      (3, "D"),
      (4, "D"),
      (5, "E"),
      (10, "G"),
      (11, "G"),
      (13, "A"),
      (14, "A"),
    ] {
      assert_eq!(buffer[(3, y)].symbol(), symbol);
      assert_eq!(buffer[(3, y)].fg, PATTERN_PREVIEW_STYLE.fg.unwrap());
      assert_eq!(buffer[(11, y)].fg, PATTERN_PREVIEW_STYLE.fg.unwrap());
      assert_eq!(buffer[(12, y)].fg, PATTERN_PREVIEW_STYLE.fg.unwrap());
      assert_eq!(buffer[(3, y)].bg, PATTERN_PREVIEW_STYLE.bg.unwrap());
      assert!(!buffer[(3, y)].modifier.contains(Modifier::UNDERLINED));
    }
    for y in [6, 9, 12] {
      for x in 0..43 {
        assert_eq!(buffer[(x, y)].symbol(), " ");
        assert_background(buffer, x, y, DEFAULT_BG);
      }
    }
    assert_eq!(buffer[(4, 2)].symbol(), "#");
    assert_eq!(buffer[(3, 7)].symbol(), "F");
    assert_eq!(buffer[(3, 7)].bg, SELECTED_FOCUSED_ROW_STYLE.bg.unwrap());
    assert!(buffer[(7, 7)].modifier.contains(Modifier::UNDERLINED));
    assert_eq!(backend.cursor_position(), Position::new(7, 7));
    assert_eq!(scroll.offset(), Position::new(0, 0));
  }

  #[test]
  fn velocity_colors_follow_notes_without_changing_other_styles() {
    let mut state = selection_state();
    fill_tracks_with_notes_and_effects(&mut state);
    let notes = &mut state.test_patterns_mut()[0].tracks[0].notes;
    for (row, velocity) in [0, 25, 50, 75, 99].into_iter().enumerate() {
      if let Some(Slot::Note(note)) = &mut notes[row] {
        note.velocity = Velocity(velocity);
      }
    }
    notes[5] = Some(Slot::OnlyEffect(Effect::Song(SongEffect::SetTempo(
      TwoDigits::new(25).unwrap(),
    ))));
    notes[6] = None;
    for mode in [UIMode::EditPatternElement, UIMode::EditSequence] {
      let mut terminal = Terminal::new(TestBackend::new(68, 16)).unwrap();
      let mut scroll = ScrollViewState::default();
      render_pattern(&mut terminal, &state, &mode, &mut scroll);
      let buffer = terminal.backend().buffer();
      let colors: Vec<_> = (0..5).map(|row| buffer[(11, row + 2)].fg).collect();
      assert!(colors.windows(2).all(|pair| pair[0] != pair[1]));
      for row in 0..5 {
        assert_eq!(buffer[(11, row + 2)].fg, buffer[(12, row + 2)].fg);
        assert_ne!(buffer[(11, row + 2)].fg, buffer[(10, row + 2)].fg);
      }
      assert_eq!(buffer[(11, 7)].fg, buffer[(10, 7)].fg);
      assert_eq!(buffer[(11, 8)].fg, buffer[(10, 8)].fg);
      let focused = &buffer[(11, 5)];
      assert_eq!(
        focused.bg,
        if mode == UIMode::EditPatternElement {
          SELECTED_FOCUSED_ROW_STYLE.bg.unwrap()
        } else {
          SELECTED_INACTIVE_FOCUSED_ROW_STYLE.bg.unwrap()
        }
      );
      assert_eq!(
        focused.modifier.contains(Modifier::UNDERLINED),
        mode == UIMode::EditPatternElement
      );
    }
  }

  #[test]
  fn previews_follow_horizontal_scroll_without_covering_scrollbar() {
    let state = preview_state();
    let mut terminal = Terminal::new(TestBackend::new(23, 15)).unwrap();
    let mut scroll = ScrollViewState::with_offset(Position::new(16, 0));
    render_pattern(&mut terminal, &state, &UIMode::EditPattern, &mut scroll);
    let buffer = terminal.backend().buffer();
    assert_eq!(scroll.offset().x, 9);
    assert_eq!(buffer[(9, 2)].symbol(), "C");
    assert_eq!(buffer[(9, 2)].fg, PATTERN_PREVIEW_STYLE.fg.unwrap());
    assert_eq!(buffer[(9, 6)].symbol(), " ");
    assert_eq!(buffer[(9, 7)].symbol(), "F");
    assert_eq!(buffer[(9, 9)].symbol(), " ");
    assert_eq!(buffer[(9, 10)].symbol(), "G");
    assert_ne!(buffer[(9, 12)].fg, PATTERN_PREVIEW_STYLE.fg.unwrap());
  }

  #[test]
  fn full_viewport_keeps_current_pattern_scrolling_without_previews() {
    let mut state = preview_state();
    state.test_patterns_mut()[2].num_rows = NonZero::new(12).unwrap();
    state.focus.row_index = 4;
    let mut terminal = Terminal::new(TestBackend::new(43, 10)).unwrap();
    let mut scroll = ScrollViewState::with_offset(Position::new(0, 3));
    render_pattern(&mut terminal, &state, &UIMode::EditPattern, &mut scroll);

    let backend = terminal.backend();
    assert_eq!(scroll.offset().y, 3);
    assert_eq!(backend.cursor_position(), Position::new(7, 3));
    assert_eq!(backend.buffer()[(3, 2)].bg, PANEL_AREA_BG);
    assert_ne!(
      backend.buffer()[(3, 2)].fg,
      PATTERN_PREVIEW_STYLE.fg.unwrap()
    );
    assert_eq!(backend.buffer()[(3, 3)].bg, FOCUSED_ROW_BG);
  }

  #[test]
  fn beat_rows_yield_to_focused_row_in_active_and_inactive_panels() {
    let mut state = selection_state();
    state.clear_pattern_selection();
    state.focus.row_index = 4;
    for (mode, focused_bg) in [
      (UIMode::EditPattern, FOCUSED_ROW_BG),
      (UIMode::EditSequence, INACTIVE_FOCUSED_ROW_BG),
    ] {
      let mut terminal = Terminal::new(TestBackend::new(68, 16)).unwrap();
      let mut scroll = ScrollViewState::default();
      render_pattern(&mut terminal, &state, &mode, &mut scroll);
      let buffer = terminal.backend().buffer();
      // Tracks start at x=3 and are 14 cells wide with a one-cell gap.
      // Row 1 starts at y=2; rows 1 and 9 are beats, and row 5 is focused.
      for x in [3, 16, 18, 31, 33] {
        assert_background(buffer, x, 2, BEAT_ROW_STYLE.bg.unwrap());
        assert_background(buffer, x, 3, PANEL_AREA_BG);
        assert_background(buffer, x, 6, focused_bg);
        assert_background(buffer, x, 10, BEAT_ROW_STYLE.bg.unwrap());
      }
    }
  }

  #[test]
  fn beat_rows_follow_scrolling_and_yield_to_selection() {
    let mut state = selection_state();
    state.clear_pattern_selection();
    state.focus.row_index = 4;
    state.set_pattern_selection(PatternPosition {
      row_index: 0,
      track_index: 0,
    });
    let mut terminal = Terminal::new(TestBackend::new(38, 12)).unwrap();
    let mut scroll = ScrollViewState::with_offset(Position::new(16, 3));
    render_pattern(&mut terminal, &state, &UIMode::EditPattern, &mut scroll);
    let buffer = terminal.backend().buffer();
    assert_eq!(scroll.offset(), Position::new(16, 3));
    // The scrolled view starts at track 2 and row 4. Row 5 is focused and
    // selected in track 2, but only focused in track 3; row 9 is a beat.
    assert_background(buffer, 3, 3, SELECTED_FOCUSED_ROW_STYLE.bg.unwrap());
    assert_background(buffer, 19, 3, FOCUSED_ROW_BG);
    assert_background(buffer, 3, 7, BEAT_ROW_STYLE.bg.unwrap());
  }

  #[test]
  fn one_row_per_beat_does_not_highlight_rows() {
    let mut state = selection_state();
    state.clear_pattern_selection();
    state.test_patterns_mut()[0].rows_per_beat = NonZero::new(1).unwrap();
    let mut terminal = Terminal::new(TestBackend::new(68, 12)).unwrap();
    let mut scroll = ScrollViewState::default();
    render_pattern(&mut terminal, &state, &UIMode::EditPattern, &mut scroll);
    let buffer = terminal.backend().buffer();
    for y in [2, 3, 4, 6, 7, 8] {
      assert_background(buffer, 3, y, PANEL_AREA_BG);
    }
    assert_background(buffer, 3, 5, FOCUSED_ROW_BG);
  }

  #[test]
  fn selection_highlights_whole_tracks_and_inclusive_rows() {
    let state = selection_state();
    let mut terminal = Terminal::new(TestBackend::new(68, 12)).unwrap();
    let mut scroll = ScrollViewState::default();
    render_pattern(&mut terminal, &state, &UIMode::EditPattern, &mut scroll);

    let buffer = terminal.backend().buffer();
    // The title and track names occupy two rows; tracks are 14 cells plus a spacer.
    for x in [0, 3, 4, 8, 11, 13, 15, 19, 23, 26, 28] {
      assert_background(buffer, x + 3, 3, PATTERN_SELECTION_STYLE.bg.unwrap());
    }
    assert_eq!(buffer[(3, 2)].symbol(), "C");
    assert_background(buffer, 3, 2, PATTERN_SELECTION_STYLE.bg.unwrap());
    assert_eq!(buffer[(33, 3)].bg, PANEL_AREA_BG);
    assert_eq!(buffer[(3, 6)].bg, BEAT_ROW_STYLE.bg.unwrap());
    assert_ne!(buffer[(17, 3)].bg, PATTERN_SELECTION_STYLE.bg.unwrap());
    assert!(!buffer[(33, 3)].modifier.contains(Modifier::UNDERLINED));
    assert!(!buffer[(17, 3)].modifier.contains(Modifier::UNDERLINED));
    assert!(!buffer[(3, 6)].modifier.contains(Modifier::UNDERLINED));
    assert!(!buffer[(3, 1)].modifier.contains(Modifier::UNDERLINED));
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
      let mut terminal = Terminal::new(TestBackend::new(68, 12)).unwrap();
      let mut scroll = ScrollViewState::default();
      render_pattern(&mut terminal, &state, &mode, &mut scroll);
      let backend = terminal.backend();
      let buffer = backend.buffer();
      for x in [0, 3, 4, 8, 11, 13, 15, 19, 23, 26, 28] {
        assert_eq!(buffer[(x + 3, 5)].bg, selected_focus_bg);
        assert_eq!(
          buffer[(x + 3, 5)].modifier.contains(Modifier::UNDERLINED),
          mode == UIMode::EditPatternElement && (x == 8 || x == 23)
        );
      }
      assert_eq!(
        buffer[(35, 5)].bg,
        if active {
          FOCUSED_ROW_BG
        } else {
          INACTIVE_FOCUSED_ROW_BG
        }
      );
      assert_eq!(backend.cursor_visible(), active);
      if active {
        assert_eq!(backend.cursor_position(), Position::new(26, 5));
      }
    }
  }

  #[test]
  fn clearing_selection_restores_unselected_background() {
    let mut state = selection_state();
    let mut terminal = Terminal::new(TestBackend::new(68, 12)).unwrap();
    let mut scroll = ScrollViewState::default();
    render_pattern(&mut terminal, &state, &UIMode::EditPattern, &mut scroll);
    assert_background(
      terminal.backend().buffer(),
      3,
      3,
      PATTERN_SELECTION_STYLE.bg.unwrap(),
    );
    state.clear_pattern_selection();
    render_pattern(&mut terminal, &state, &UIMode::EditPattern, &mut scroll);
    assert_background(terminal.backend().buffer(), 3, 3, PANEL_AREA_BG);
    assert_background(terminal.backend().buffer(), 3, 5, FOCUSED_ROW_BG);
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

    let mut terminal = Terminal::new(TestBackend::new(38, 10)).unwrap();
    let mut scroll = ScrollViewState::with_offset(Position::new(16, 2));
    render_pattern(&mut terminal, &state, &UIMode::EditPattern, &mut scroll);

    assert_eq!(scroll.offset(), Position::new(16, 2));
    let backend = terminal.backend();
    let buffer = backend.buffer();
    for x in [0, 12, 15, 27] {
      assert_background(buffer, x + 3, 5, PATTERN_SELECTION_STYLE.bg.unwrap());
      assert_background(buffer, x + 3, 4, SELECTED_FOCUSED_ROW_STYLE.bg.unwrap());
      assert_background(buffer, x + 3, 6, PATTERN_SELECTION_STYLE.bg.unwrap());
      assert!(!buffer[(x + 3, 3)].modifier.contains(Modifier::UNDERLINED));
    }
    assert!(!buffer[(18, 5)].modifier.contains(Modifier::UNDERLINED));
    assert!(backend.cursor_visible());
    assert_eq!(backend.cursor_position(), Position::new(28, 4));
  }

  #[test]
  fn editing_marks_each_target_column_without_losing_selection_or_cursor() {
    for (column, offset, width) in [
      (TrackColumn::Note, 0, 3),
      (TrackColumn::Instrument, 4, 2),
      (TrackColumn::Velocity, 8, 2),
      (TrackColumn::Effect, 11, 3),
    ] {
      let mut state = selection_state();
      fill_tracks_with_notes_and_effects(&mut state);
      state.focus.track_column = column;
      let mut terminal = Terminal::new(TestBackend::new(68, 12)).unwrap();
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
        for x in 0..30 {
          let within_column = x % 15 >= offset && x % 15 < offset + width && x % 15 != 14;
          assert_eq!(
            buffer[(x + 3, y)].modifier.contains(Modifier::UNDERLINED),
            within_column,
            "{column:?} at ({x}, {y})"
          );
        }
      }
      assert_eq!(
        buffer[(offset + 3, 3)].bg,
        PATTERN_SELECTION_STYLE.bg.unwrap()
      );
      assert!(backend.cursor_visible());
      assert_eq!(backend.cursor_position(), Position::new(18 + offset, 5));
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
    let mut terminal = Terminal::new(TestBackend::new(38, 10)).unwrap();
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
      for x in [10, 11, 12, 25, 26, 27] {
        assert!(buffer[(x + 3, y)].modifier.contains(Modifier::UNDERLINED));
      }
      assert!(!buffer[(12, y)].modifier.contains(Modifier::UNDERLINED));
    }
    assert!(!buffer[(15, 3)].modifier.contains(Modifier::UNDERLINED));
    assert_eq!(buffer[(15, 5)].bg, PATTERN_SELECTION_STYLE.bg.unwrap());
    assert_eq!(backend.cursor_position(), Position::new(28, 4));
  }

  #[test]
  fn single_slot_editing_and_inactive_panel_keep_their_styles() {
    let mut state = selection_state();
    fill_tracks_with_notes_and_effects(&mut state);
    state.clear_pattern_selection();
    let mut terminal = Terminal::new(TestBackend::new(68, 12)).unwrap();
    let mut scroll = ScrollViewState::default();
    render_pattern(
      &mut terminal,
      &state,
      &UIMode::EditPatternElement,
      &mut scroll,
    );
    let buffer = terminal.backend().buffer();
    assert!(buffer[(27, 5)].modifier.contains(Modifier::UNDERLINED));
    assert!(!buffer[(27, 4)].modifier.contains(Modifier::UNDERLINED));
    assert_eq!(buffer[(27, 5)].bg, FOCUSED_ROW_BG);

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
      27,
      5,
      SELECTED_INACTIVE_FOCUSED_ROW_STYLE.bg.unwrap(),
    );
    assert_background(backend.buffer(), 11, 3, PATTERN_SELECTION_STYLE.bg.unwrap());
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
        11,
        3,
        [[false, true, true, false], [true, true, false, false]],
      ),
    ] {
      state.focus.track_column = column;
      let mut terminal = Terminal::new(TestBackend::new(68, 12)).unwrap();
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
              buffer[(track as u16 * 15 + x + 3, row as u16 + 2)]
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
    let mut terminal = Terminal::new(TestBackend::new(68, 12)).unwrap();
    let mut scroll = ScrollViewState::default();
    render_pattern(
      &mut terminal,
      &state,
      &UIMode::EditPatternElement,
      &mut scroll,
    );
    let backend = terminal.backend();
    assert!(
      !backend.buffer()[(27, 5)]
        .modifier
        .contains(Modifier::UNDERLINED)
    );
    assert!(backend.cursor_visible());
    assert_eq!(backend.cursor_position(), Position::new(26, 5));
  }
}
