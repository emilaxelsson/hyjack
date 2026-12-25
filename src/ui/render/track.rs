use nonempty::NonEmpty;
use ratatui::Frame;
use ratatui::layout::{Offset, Position, Rect, Size};
use ratatui::style::{Modifier, Style};
use ratatui::widgets::{Block, Paragraph};
use tui_scrollview::{ScrollView, ScrollViewState, ScrollbarVisibility};

use crate::state::pattern::{
  Effect, NoteEffect, Octave, Pattern, PatternElementTarget, PatternSelection, Semitone, Slot,
  SongEffect, TrackColumn,
};
use crate::ui::common::rect_from_origin;
use crate::ui::render::style::{
  ELEMENT_EDITING_FOCUSED_ROW_STYLE, FOCUSED_ROW_STYLE, INACTIVE_FOCUSED_ROW_STYLE,
  PANEL_AREA_STYLE, PATTERN_SELECTION_STYLE, SELECTED_ELEMENT_EDITING_FOCUSED_ROW_STYLE,
  SELECTED_FOCUSED_ROW_STYLE, SELECTED_INACTIVE_FOCUSED_ROW_STYLE, SUB_TITLE_STYLE, default_block,
};

pub const TRACK_COLUMN_WIDTH: u16 = 15;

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
  /// An element is being edited in this track.
  ElementEditing,
}

impl TrackActivity {
  fn focused_row_style(self, selected: bool) -> Style {
    match (self, selected) {
      (Self::Inactive, false) => INACTIVE_FOCUSED_ROW_STYLE,
      (Self::Active, false) => FOCUSED_ROW_STYLE,
      (Self::ElementEditing, false) => ELEMENT_EDITING_FOCUSED_ROW_STYLE,
      (Self::Inactive, true) => SELECTED_INACTIVE_FOCUSED_ROW_STYLE,
      (Self::Active, true) => SELECTED_FOCUSED_ROW_STYLE,
      (Self::ElementEditing, true) => SELECTED_ELEMENT_EDITING_FOCUSED_ROW_STYLE,
    }
  }
}

fn draw_track_background(
  scroll_view: &mut ScrollView,
  current_track_area: Rect,
  focused_row_area: Rect,
  activity: TrackActivity,
  selection: Option<PatternSelection>,
) {
  let focused_row_track_area = focused_row_area.intersection(current_track_area);
  scroll_view.render_widget(Block::default().style(PANEL_AREA_STYLE), current_track_area);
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
  target: PatternElementTarget,
) {
  if !target.slots.tracks().contains(&track_index) {
    return;
  }
  let rows = target.slots.rows();
  let area = Rect {
    x: (track_start_offset(track_index) + track_column_offset(&target.column)) as u16,
    y: *rows.start() as u16,
    width: track_column_width(&target.column),
    height: (rows.end() - rows.start() + 1) as u16,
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
    selection.filter(|selection| selection.tracks().contains(&track_index)),
  );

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
  }

  if let Some(target) = editing_target {
    mark_editing_target(scroll_view, track_index, target);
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
    let track_activity =
      if editing_target.is_some_and(|target| target.slots.cursor.track_index == track_index) {
        TrackActivity::ElementEditing
      } else {
        activity
      };
    draw_track(
      scroll_view,
      focused_row_area,
      track_activity,
      track_index,
      current_pattern,
      selection,
      editing_target,
    );
  }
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
