use nonempty::NonEmpty;
use ratatui::Frame;
use ratatui::layout::{Offset, Position, Rect, Size};
use ratatui::style::{Color, Modifier, Style};
use ratatui::widgets::{Block, Paragraph};
use tui_scrollview::{ScrollView, ScrollViewState, ScrollbarVisibility};

use crate::state::pattern::{
  Effect, NoteEffect, Octave, Pattern, PatternElementTarget, PatternSelection, Semitone, Slot,
  SongEffect, TrackColumn, Velocity,
};
use crate::ui::common::rect_from_origin;
use crate::ui::render::style::{
  BEAT_ROW_STYLE, FOCUSED_ROW_STYLE, INACTIVE_FOCUSED_ROW_STYLE, PANEL_AREA_STYLE,
  PATTERN_PREVIEW_STYLE, PATTERN_SELECTION_STYLE, SELECTED_FOCUSED_ROW_STYLE,
  SELECTED_INACTIVE_FOCUSED_ROW_STYLE, SUB_TITLE_STYLE, default_block,
};

pub const TRACK_COLUMN_WIDTH: u16 = 15;

/// Map velocity to a bright, cool-to-warm gradient for dark backgrounds.
///
/// RGB channels are interpolated between evenly spaced palette colors over
/// 0..=99; velocities above that range are clamped to the warm endpoint.
fn velocity_color(velocity: Velocity) -> Color {
  const COLORS: [(u16, u16, u16); 5] = [
    (160, 180, 255),
    (100, 255, 255),
    (120, 255, 120),
    (255, 240, 100),
    (255, 130, 130),
  ];
  // Scale across palette segments; the last segment also includes the upper endpoint.
  let max = u16::from(Velocity::MAX);
  let position = u16::from(velocity.0.min(Velocity::MAX)) * (COLORS.len() as u16 - 1);
  let index = usize::from(position / max).min(COLORS.len() - 2);
  let fraction = position - index as u16 * max;
  let interpolate =
    |start: u16, end: u16| ((start * (max - fraction) + end * fraction) / max) as u8;
  let (r1, g1, b1) = COLORS[index];
  let (r2, g2, b2) = COLORS[index + 1];
  Color::Rgb(
    interpolate(r1, r2),
    interpolate(g1, g2),
    interpolate(b1, b2),
  )
}

fn tracker_note_text(octave: Octave, semitone: Semitone) -> String {
  const NAMES: [&str; 12] = [
    "C-", "C#", "D-", "D#", "E-", "F-", "F#", "G-", "G#", "A-", "A#", "B-",
  ];
  let name = NAMES[(semitone.0 as usize) % 12];
  format!("{}{}", name, octave.0)
}

fn note_cell_text(slot: &Option<Slot>) -> String {
  if let Some(slot) = slot {
    let effect = match slot.effect() {
      Some(Effect::Song(SongEffect::SetTempo(tempo))) => format!("T{:02}", tempo.get()),
      Some(Effect::Note(NoteEffect::Delay(delay))) => format!("D{:02}", delay.get()),
      Some(Effect::Note(NoteEffect::Advance(advance))) => format!("E{:02}", advance.get()),
      None => "···".to_owned(),
    };
    let note = match slot.note() {
      Some(note) => format!(
        "{} {:02} v{:02}",
        tracker_note_text(note.octave, note.semitone),
        note.instrument.0,
        note.velocity.0,
      ),
      None => "··· ··  ··".to_owned(),
    };
    format!("{note}  {effect}")
  } else {
    "··· ··  ··  ···".to_string()
  }
}

/// Compute the x offset of a track column within a track.
pub fn track_column_offset(column: &TrackColumn) -> usize {
  match column {
    TrackColumn::Note => 0,
    TrackColumn::Instrument => 4,
    TrackColumn::Velocity => 8,
    TrackColumn::Effect => 12,
  }
}

fn track_column_width(column: &TrackColumn) -> u16 {
  match column {
    TrackColumn::Instrument | TrackColumn::Velocity => 2,
    TrackColumn::Note | TrackColumn::Effect => 3,
  }
}

/// Compute the starting x offset of a track based on its index in the pattern.
pub fn track_start_offset(track_index: usize) -> usize {
  track_index * (TRACK_COLUMN_WIDTH as usize + 1)
}

#[derive(Clone, Copy)]
pub enum TrackActivity {
  /// The pattern panel is inactive.
  Inactive,
  /// The pattern panel is active.
  Active,
}

impl TrackActivity {
  fn focused_row_style(self, selected: bool) -> Style {
    match (self, selected) {
      (Self::Inactive, false) => INACTIVE_FOCUSED_ROW_STYLE,
      (Self::Active, false) => FOCUSED_ROW_STYLE,
      (Self::Inactive, true) => SELECTED_INACTIVE_FOCUSED_ROW_STYLE,
      (Self::Active, true) => SELECTED_FOCUSED_ROW_STYLE,
    }
  }
}

fn draw_track_background(
  scroll_view: &mut ScrollView,
  current_track_area: Rect,
  focused_row_area: Rect,
  activity: TrackActivity,
  rows_per_beat: usize,
  selection: Option<PatternSelection>,
) {
  let focused_row_track_area = focused_row_area.intersection(current_track_area);
  scroll_view.render_widget(Block::default().style(PANEL_AREA_STYLE), current_track_area);
  // Selection and focus are painted afterward so they take precedence over beats.
  if rows_per_beat > 1 {
    for row in (0..current_track_area.height).step_by(rows_per_beat) {
      scroll_view.render_widget(
        Block::default().style(BEAT_ROW_STYLE),
        Rect::new(current_track_area.x, row, current_track_area.width, 1),
      );
    }
  }
  if let Some(selection) = selection {
    let rows = selection.rows();
    let selected_area = Rect {
      x: current_track_area.x,
      y: *rows.start() as u16,
      width: TRACK_COLUMN_WIDTH,
      height: (rows.end() - rows.start() + 1) as u16,
    };
    scroll_view.render_widget(
      Block::default().style(PATTERN_SELECTION_STYLE),
      selected_area,
    );
  }
  // The focused row is painted last and needs a distinct style when selected.
  let focused_row_selected =
    selection.is_some_and(|selection| selection.rows().contains(&(focused_row_area.y as usize)));
  scroll_view.render_widget(
    Block::default().style(activity.focused_row_style(focused_row_selected)),
    focused_row_track_area,
  );
}

/// Mark editing targets by adding underlining to the edited elements.
fn mark_editing_target(
  scroll_view: &mut ScrollView,
  track_index: usize,
  row_index: usize,
  slot: &Slot,
  target: PatternElementTarget,
) {
  let has_element = match target.column {
    TrackColumn::Effect => slot.effect().is_some(),
    TrackColumn::Note | TrackColumn::Instrument | TrackColumn::Velocity => slot.note().is_some(),
  };
  if !target.slots.rows().contains(&row_index) || !has_element {
    return;
  }
  let area = Rect {
    x: (track_start_offset(track_index) + track_column_offset(&target.column)) as u16,
    y: row_index as u16,
    width: track_column_width(&target.column),
    height: 1,
  };
  // Overlay only the modifier so that text and selection backgrounds remain visible.
  scroll_view.render_widget(
    Block::default().style(Style::new().add_modifier(Modifier::UNDERLINED)),
    area,
  );
}

fn draw_track(
  scroll_view: &mut ScrollView,
  focused_row_area: Rect,
  activity: TrackActivity,
  track_index: usize,
  pattern: &Pattern,
  selection: Option<PatternSelection>,
  editing_target: Option<PatternElementTarget>,
) {
  let num_rows = pattern.num_rows.get();
  let track = pattern.tracks.get(track_index);
  let current_track_area = Rect {
    x: track_start_offset(track_index) as u16,
    y: 0,
    width: TRACK_COLUMN_WIDTH,
    height: num_rows as u16,
  };
  draw_track_background(
    scroll_view,
    current_track_area,
    focused_row_area,
    activity,
    usize::from(pattern.rows_per_beat.get()),
    selection.filter(|selection| selection.tracks().contains(&track_index)),
  );
  let editing_target = editing_target.filter(|target| target.slots.tracks().contains(&track_index));

  for row_idx in 0..num_rows {
    let note = track
      .and_then(|track| track.notes.get(row_idx))
      .unwrap_or(&None);
    let cell_text = note_cell_text(note);
    let cell_area = Rect {
      x: current_track_area.x,
      y: row_idx as u16,
      width: TRACK_COLUMN_WIDTH,
      height: 1,
    };
    scroll_view.render_widget(Paragraph::new(cell_text), cell_area);
    if let Some(note) = note.as_ref().and_then(Slot::note) {
      // Overlay only foreground color, preserving selection and focused-row backgrounds.
      scroll_view.render_widget(
        Block::default().style(Style::new().fg(velocity_color(note.velocity))),
        Rect::new(
          current_track_area.x + track_column_offset(&TrackColumn::Velocity) as u16,
          row_idx as u16,
          track_column_width(&TrackColumn::Velocity),
          1,
        ),
      );
    }
    if let (Some(target), Some(slot)) = (editing_target, note.as_ref()) {
      mark_editing_target(scroll_view, track_index, row_idx, slot, target);
    }
  }
}

pub fn draw_tracks(
  current_pattern: &Pattern,
  track_titles: &NonEmpty<String>,
  scroll_view: &mut ScrollView,
  focused_row_area: Rect,
  activity: TrackActivity,
  editing_target: Option<PatternElementTarget>,
  selection: Option<PatternSelection>,
) {
  for track_index in 0..track_titles.len() {
    draw_track(
      scroll_view,
      focused_row_area,
      activity,
      track_index,
      current_pattern,
      selection,
      editing_target,
    );
  }
}

/// Draw dimmed pattern rows without focus, selection, or scrollbars.
///
/// `first_row` is the zero-based pattern row at the top of `area`; its height
/// determines how many rows are drawn. Missing tracks and slots appear empty.
/// `content_width` is the unscrolled width of all `track_count` tracks, and
/// `horizontal_offset` aligns the preview with the current pattern's scroll position.
/// An empty `area` draws nothing.
pub fn draw_pattern_preview(
  frame: &mut Frame,
  pattern: &Pattern,
  track_count: usize,
  first_row: usize,
  area: Rect,
  content_width: u16,
  horizontal_offset: u16,
) {
  if area.is_empty() {
    return;
  }
  let mut scroll_view = ScrollView::new(Size::new(content_width, area.height))
    .scrollbars_visibility(ScrollbarVisibility::Never);
  for track_index in 0..track_count {
    let track = pattern.tracks.get(track_index);
    let x = track_start_offset(track_index) as u16;
    scroll_view.render_widget(
      Block::default().style(PATTERN_PREVIEW_STYLE),
      Rect::new(x, 0, TRACK_COLUMN_WIDTH, area.height),
    );
    for row in 0..area.height {
      let slot = track
        .and_then(|track| track.notes.get(first_row + row as usize))
        .unwrap_or(&None);
      scroll_view.render_widget(
        Paragraph::new(note_cell_text(slot)),
        Rect::new(x, row, TRACK_COLUMN_WIDTH, 1),
      );
    }
  }
  let mut scroll_state = ScrollViewState::with_offset(Position::new(horizontal_offset, 0));
  frame.render_stateful_widget(scroll_view, area, &mut scroll_state);
}

pub fn draw_track_names(
  frame: &mut Frame,
  tracks_area: Rect,
  horizontal_scroll_offset: u16,
  track_titles: &NonEmpty<String>,
  content_width: u16,
) {
  let mut scroll_view =
    ScrollView::new(Size::new(content_width, 1)).scrollbars_visibility(ScrollbarVisibility::Never);

  scroll_view.render_widget(default_block(), rect_from_origin(tracks_area.as_size()));

  let distance = TRACK_COLUMN_WIDTH as i32 + 1;
  let offset = Offset { x: distance, y: 0 };
  let mut current_track_area = Rect {
    x: 0,
    y: 0,
    width: TRACK_COLUMN_WIDTH,
    height: 1,
  };
  for title in track_titles {
    scroll_view.render_widget(
      Paragraph::new(title.clone()).style(SUB_TITLE_STYLE),
      current_track_area,
    );
    current_track_area = current_track_area.offset(offset);
  }

  let scroll_offset = Position {
    x: horizontal_scroll_offset,
    y: 0,
  };
  let mut scroll_state = ScrollViewState::with_offset(scroll_offset);
  frame.render_stateful_widget(scroll_view, tracks_area, &mut scroll_state);
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::utils::TwoDigits;

  #[test]
  fn velocity_gradient_is_bright_and_smooth_from_cool_to_warm() {
    let colors: Vec<_> = (0..=Velocity::MAX)
      .map(|velocity| match velocity_color(Velocity(velocity)) {
        Color::Rgb(r, g, b) => [r, g, b],
        _ => panic!("velocity colors must use RGB"),
      })
      .collect();
    assert!(colors[0][2] > colors[0][0]);
    let warmest = colors.last().unwrap();
    assert!(warmest[0] > warmest[2]);
    // Keep every color bright on dark backgrounds and avoid abrupt steps.
    for color in &colors {
      assert!(color.iter().all(|channel| *channel >= 100));
      assert!(color.iter().any(|channel| *channel >= 230));
    }
    for pair in colors.windows(2) {
      for (a, b) in pair[0].iter().zip(pair[1]) {
        assert!(a.abs_diff(b) <= 8);
      }
    }
  }

  #[test]
  fn effects_render_in_the_three_character_column() {
    let constructors: [(fn(TwoDigits) -> Effect, char); 3] = [
      (|value| Effect::Song(SongEffect::SetTempo(value)), 'T'),
      (|value| Effect::Note(NoteEffect::Delay(value)), 'D'),
      (|value| Effect::Note(NoteEffect::Advance(value)), 'E'),
    ];
    let mut note = crate::state::test_state()
      .get_current_pattern()
      .get_note(0, 0)
      .unwrap();
    for (constructor, prefix) in constructors {
      for value in [0, 3, 20, 99] {
        note.effect = Some(constructor(TwoDigits::new(value).unwrap()));
        assert_eq!(
          note_cell_text(&Some(Slot::Note(note.clone()))),
          format!("C-3 00 v50  {prefix}{value:02}")
        );
      }
    }
    note.effect = None;
    assert_eq!(note_cell_text(&Some(Slot::Note(note))), "C-3 00 v50  ···");
    assert_eq!(note_cell_text(&None), "··· ··  ··  ···");
    for (constructor, prefix) in constructors {
      let slot = Slot::OnlyEffect(constructor(TwoDigits::new(35).unwrap()));
      assert_eq!(
        note_cell_text(&Some(slot)),
        format!("··· ··  ··  {prefix}35")
      );
    }
  }
}
