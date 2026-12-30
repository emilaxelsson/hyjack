use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::io;
use std::num::NonZeroU8;
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use midir::{MidiOutput, MidiOutputConnection};

use crate::state::AppState;
use crate::state::instruments::Instruments;
use crate::state::pattern::{
  Effect, Note, NoteEffect, Pattern, Slot, SongEffect, midi_pitch_from_octave,
};
use crate::terminal::prompt_choice;

const MIDI_CHANNEL: u8 = 0;
pub const MIDI_PROGRAM_CHANGE: u8 = 0xc0;
pub const MIDI_NOTE_ON: u8 = 0x90;
pub const MIDI_NOTE_OFF: u8 = 0x80;

#[derive(Default)]
pub struct PlayerState {
  pub time: Duration,
  pub sequence_index: usize,
  pub row_index: usize,
}

impl PlayerState {
  pub fn restart(&mut self) {
    self.sequence_index = 0;
    self.row_index = 0;
  }

  pub fn previous_pattern(&mut self) {
    if self.sequence_index > 0 {
      self.sequence_index -= 1;
    }
    self.row_index = 0;
  }

  pub fn next_pattern(&mut self, end_of_song: usize) {
    if self.sequence_index < end_of_song {
      self.sequence_index += 1;
      self.row_index = 0;
    }
  }
}

pub trait MidiSink {
  fn send(&mut self, message: &[u8]) -> Result<()>;
}

pub struct SilentMidiSink;

impl MidiSink for SilentMidiSink {
  fn send(&mut self, _message: &[u8]) -> Result<()> {
    Ok(())
  }
}

pub struct SystemMidiSink(MidiOutputConnection);

impl MidiSink for SystemMidiSink {
  fn send(&mut self, message: &[u8]) -> Result<()> {
    self.0.send(message)?;
    Ok(())
  }
}

pub fn select_midi_sink() -> Result<Box<dyn MidiSink>> {
  let midi_output = MidiOutput::new("Hyjack")?;
  let ports = midi_output.ports();
  if ports.is_empty() {
    println!("No MIDI output ports found. Playback will be silent.");
    return Ok(Box::new(SilentMidiSink));
  }

  let mut choices = vec!["Silent playback".to_owned()];
  for port in &ports {
    choices.push(midi_output.port_name(port)?);
  }
  let choices: Vec<&str> = choices.iter().map(String::as_str).collect();
  let selection = prompt_choice(
    &mut io::stdin().lock(),
    &mut io::stdout(),
    "♫ MIDI output:",
    &choices,
    0,
    None,
  )?;
  if selection == 0 {
    return Ok(Box::new(SilentMidiSink));
  }
  let connection = midi_output
    .connect(&ports[selection - 1], "Hyjack output")
    .map_err(|_| anyhow::anyhow!("Could not connect to MIDI output"))?;
  Ok(Box::new(SystemMidiSink(connection)))
}

struct Playback {
  start_at: Instant,
  start_time: i128,
  next_row_at: Instant,
  timeline: Timeline,
  /// True if playback started or sought beyond the loop end; false otherwise.
  /// When true, playback wraps at the song end before reaching the loop end,
  /// so notes after that wrap are shifted by one song duration on the timeline.
  initial_wrap: bool,
  /// Priority queue containing the next occurrence of each timeline note.
  ///
  /// `Reverse` puts the earliest event first, including early notes from a
  /// subsequent loop. After dispatch, the next occurrence is inserted.
  pending_notes: BinaryHeap<Reverse<ScheduledNote>>,
}

struct TimelineRow {
  start_time: Duration,
  duration: Duration,
}

#[derive(Debug, PartialEq, Eq)]
struct NoteEvent {
  /// Signed nanoseconds from the song start. An early note can have a negative
  /// time when its delay places it before the first row boundary.
  time: i128,
  sequence_index: usize,
  row_index: usize,
  track_index: usize,
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct ScheduledNote {
  time: i128,
  track_index: usize,
  /// Identifies the song traversal for this occurrence: zero is the initial
  /// traversal, and each subsequent loop increments it. Used to schedule the
  /// next occurrence without duplicating notes across loop boundaries.
  cycle: u64,
  sequence_index: usize,
  row_index: usize,
  event_index: usize,
}

/// Cached timing data for every row in each playable sequence title.
struct Timeline {
  /// Cached row timing data. The outer index is the sequence index and the inner index is
  /// the row index.
  rows: Vec<Vec<TimelineRow>>,
  notes: Vec<NoteEvent>,
  duration: Duration,
  loop_start: usize,
  loop_end: usize,
  loop_duration: Duration,
}

#[derive(Default)]
pub struct Player {
  state: PlayerState,
  playback: Option<Playback>,
  output: NoteOutput,
}

impl Player {
  pub fn state(&self) -> &PlayerState {
    &self.state
  }

  pub fn state_mut(&mut self) -> &mut PlayerState {
    &mut self.state
  }

  /// Take the most recent mapping warning since the previous call, if any.
  pub fn take_mapping_warning(&mut self) -> Option<String> {
    self.output.mapping_warning.take()
  }

  pub fn emit_note_on(
    &mut self,
    instruments: &Instruments,
    note: &Note,
    midi: &mut dyn MidiSink,
  ) -> Result<()> {
    self.output.play_note(instruments, note, midi, true)
  }

  /// Start at the editor position, or at the beginning if the focus is in the pool.
  pub fn start(&mut self, song: &AppState, midi: &mut dyn MidiSink, now: Instant) -> Result<()> {
    if self.playback.is_some() {
      bail!("Player is already running");
    }

    let sequence_index = song.sequence().focus_index;
    if sequence_index <= song.sequence().end_of_song {
      self.state.sequence_index = sequence_index;
      self.state.row_index = song.focus.row_index;
    } else {
      self.state.restart();
    }

    self.output.last_program = None;
    self.playback = Some(Playback::start(
      song,
      &mut self.state,
      &mut self.output,
      midi,
      now,
    )?);
    Ok(())
  }

  pub fn next_deadline(&self) -> Option<Instant> {
    self.playback.as_ref().map(Playback::next_deadline)
  }

  pub fn tick(&mut self, song: &AppState, midi: &mut dyn MidiSink, now: Instant) -> Result<()> {
    self
      .playback
      .as_mut()
      .ok_or_else(|| anyhow::anyhow!("Player is not running"))?
      .tick(song, &mut self.state, &mut self.output, midi, now)
  }

  pub fn stop(&mut self) {
    self.playback = None;
  }

  /// Restart at the beginning.
  pub fn restart(&mut self, song: &AppState, midi: &mut dyn MidiSink, now: Instant) -> Result<()> {
    self.state.restart();
    self.reschedule(song, midi, now)
  }

  /// Jump to the start of the previous pattern, or restart the first pattern.
  pub fn previous_pattern(
    &mut self,
    song: &AppState,
    midi: &mut dyn MidiSink,
    now: Instant,
  ) -> Result<()> {
    self.state.previous_pattern();
    self.reschedule(song, midi, now)
  }

  /// Jump to the next song pattern, leaving active playback unchanged at the end.
  pub fn next_pattern(
    &mut self,
    song: &AppState,
    midi: &mut dyn MidiSink,
    now: Instant,
  ) -> Result<()> {
    let previous_index = self.state.sequence_index;
    self.state.next_pattern(song.sequence().end_of_song);
    if self.state.sequence_index != previous_index {
      self.reschedule(song, midi, now)?;
    }
    Ok(())
  }

  /// Rebase the active timeline after a cursor jump; stopped players need no schedule.
  fn reschedule(&mut self, song: &AppState, midi: &mut dyn MidiSink, now: Instant) -> Result<()> {
    if let Some(playback) = &mut self.playback {
      playback.seek(song, &mut self.state, &mut self.output, midi, now)?;
    }
    Ok(())
  }

  /// Keep the stopped playback position within the current song after an edit.
  ///
  /// Only call while stopped: this does not rebuild an active playback timeline.
  pub fn normalize_position(&mut self, song: &AppState) {
    normalize_position(song, &mut self.state);
  }
}

impl Playback {
  fn start(
    song: &AppState,
    player: &mut PlayerState,
    output: &mut NoteOutput,
    midi: &mut dyn MidiSink,
    now: Instant,
  ) -> Result<Self> {
    normalize_position(song, player);
    let timeline = Timeline::from_song(song)?;
    let mut playback = Self {
      start_at: now,
      start_time: 0,
      next_row_at: now,
      timeline,
      // The call to `seek` below may make this true
      initial_wrap: false,
      pending_notes: BinaryHeap::new(),
    };
    playback.seek(song, player, output, midi, now)?;
    Ok(playback)
  }

  /// Rebuild the note queue relative to the selected row, using the same early-note
  /// clamping and loop rules as playback start. Previously queued notes must not survive.
  fn seek(
    &mut self,
    song: &AppState,
    player: &mut PlayerState,
    output: &mut NoteOutput,
    midi: &mut dyn MidiSink,
    now: Instant,
  ) -> Result<()> {
    let row = self.timeline.row(player)?;
    player.time = row.start_time;
    self.start_at = now;
    self.start_time = Timeline::duration_nanos(player.time);
    self.next_row_at = now + row.duration;
    self.initial_wrap = player.sequence_index > self.timeline.loop_end;
    self.pending_notes.clear();

    for event_index in 0..self.timeline.notes.len() {
      if let Some(scheduled) = self.initial_note(event_index, player) {
        self.pending_notes.push(Reverse(scheduled));
      }
    }

    // The MIDI device retains its current program across a seek.
    self.tick(song, player, output, midi, now)
  }

  /// Returns the first scheduled occurrence of a note after a seek, or `None`
  /// if it will not be played. The initial path plays once; notes in the loop
  /// region are rescheduled on subsequent traversals.
  fn initial_note(&self, event_index: usize, player: &PlayerState) -> Option<ScheduledNote> {
    let event = &self.timeline.notes[event_index];
    let in_loop = self.timeline.in_loop(event.sequence_index);
    let after_position =
      (event.sequence_index, event.row_index) >= (player.sequence_index, player.row_index);
    let on_initial_path = if self.initial_wrap {
      after_position || event.sequence_index <= self.timeline.loop_end
    } else {
      after_position && event.sequence_index <= self.timeline.loop_end
    };
    if !on_initial_path && !in_loop {
      return None;
    }

    // Clamp only notes ahead of the seek position; an already missed early note
    // from a later traversal must not be played immediately.
    let cycle = u64::from(!on_initial_path);
    let scheduled = self.schedule_note(event_index, cycle, on_initial_path && after_position);
    if !in_loop && scheduled.time < self.start_time {
      return None;
    }
    Some(scheduled)
  }

  fn next_deadline(&self) -> Instant {
    self
      .note_deadline()
      .map_or(self.next_row_at, |note_at| self.next_row_at.min(note_at))
  }

  fn tick(
    &mut self,
    song: &AppState,
    player: &mut PlayerState,
    output: &mut NoteOutput,
    midi: &mut dyn MidiSink,
    now: Instant,
  ) -> Result<()> {
    while now >= self.next_deadline() {
      let note_at = self.note_deadline();
      // Row boundaries take precedence over notes at the same instant.
      if note_at.is_none_or(|note_at| self.next_row_at <= note_at) {
        advance_position(
          song,
          player,
          self.timeline.loop_start,
          self.timeline.loop_end,
        )?;
        let row = self.timeline.row(player)?;
        player.time = row.start_time;
        self.next_row_at += row.duration;
      } else {
        let scheduled = &self
          .pending_notes
          .peek()
          .expect("note deadline has an event")
          .0;
        let event = &self.timeline.notes[scheduled.event_index];
        let note = pattern_at(song, event.sequence_index)?
          .tracks
          .get(event.track_index)
          .and_then(|track| track.notes.get(event.row_index))
          .and_then(Option::as_ref)
          .and_then(Slot::note)
          .ok_or_else(|| anyhow::anyhow!("Scheduled note is missing from the song"))?;
        let event_index = scheduled.event_index;
        let next_cycle = scheduled.cycle + 1;
        let repeats = self.timeline.in_loop(event.sequence_index);
        if song.instruments().is_audible(note.instrument) {
          output.play_note(song.instruments(), note, midi, false)?;
        }
        self.pending_notes.pop();
        if repeats {
          self
            .pending_notes
            .push(Reverse(self.schedule_note(event_index, next_cycle, false)));
        }
      }
    }
    Ok(())
  }

  fn schedule_note(&self, event_index: usize, mut cycle: u64, clamp: bool) -> ScheduledNote {
    let event = &self.timeline.notes[event_index];
    let loop_duration = Timeline::duration_nanos(self.timeline.loop_duration);
    // Entries reached after the initial song-end wrap are shifted by one song duration.
    let offset = if self.initial_wrap && event.sequence_index <= self.timeline.loop_end {
      Timeline::duration_nanos(self.timeline.duration)
    } else {
      0
    };
    let mut time = event.time + offset + i128::from(cycle) * loop_duration;
    if clamp {
      time = time.max(self.start_time);
    } else if self.timeline.in_loop(event.sequence_index) {
      while time < self.start_time {
        cycle += 1;
        time += loop_duration;
      }
    }
    ScheduledNote {
      time,
      track_index: event.track_index,
      cycle,
      sequence_index: event.sequence_index,
      row_index: event.row_index,
      event_index,
    }
  }

  fn note_deadline(&self) -> Option<Instant> {
    self.pending_notes.peek().map(|scheduled| {
      let nanos = scheduled.0.time - self.start_time;
      let seconds = u64::try_from(nanos / 1_000_000_000)
        .expect("scheduled note deadline must fit in a duration");
      let subsec_nanos = u32::try_from(nanos % 1_000_000_000)
        .expect("scheduled note deadline must not precede playback start");
      self.start_at + Duration::new(seconds, subsec_nanos)
    })
  }
}

/// Shared MIDI output state for playback and preview, retained across seeks and stops.
struct NoteOutput {
  /// Last selected MIDI program, or `None` when it must be selected again.
  last_program: Option<u8>,
  /// Last sounding (program, pitch) for each auto-stop Hyjack instrument index.
  sounding: [Option<(u8, u8)>; 256],
  /// Only the latest warning is retained when several notes are skipped in one tick.
  mapping_warning: Option<String>,
}

impl Default for NoteOutput {
  fn default() -> Self {
    Self {
      last_program: None,
      sounding: [None; 256],
      mapping_warning: None,
    }
  }
}

impl NoteOutput {
  fn select_program(&mut self, program: u8, midi: &mut dyn MidiSink, force: bool) -> Result<()> {
    if force || self.last_program != Some(program) {
      midi.send(&[MIDI_PROGRAM_CHANGE | MIDI_CHANNEL, program])?;
      self.last_program = Some(program);
    }
    Ok(())
  }

  fn stop_previous_note(&mut self, index: usize, midi: &mut dyn MidiSink) -> Result<()> {
    if let Some((previous_program, previous_pitch)) = self.sounding[index] {
      // The previous note may have been mapped to a different target program.
      self.select_program(previous_program, midi, false)?;
      midi.send(&[MIDI_NOTE_OFF | MIDI_CHANNEL, previous_pitch, 0])?;
      self.sounding[index] = None;
    }
    Ok(())
  }

  /// Resolve and send a note, stopping the previous note for auto-stop instruments.
  fn play_note(
    &mut self,
    instruments: &Instruments,
    note: &Note,
    midi: &mut dyn MidiSink,
    preview: bool,
  ) -> Result<()> {
    // Resolve first so an unmapped new note does not interrupt the previous one.
    let input_pitch = midi_pitch_from_octave(note.octave, note.semitone);
    let (program, pitch) = match instruments.resolve(note.instrument, input_pitch) {
      Ok(mapping) => mapping,
      Err(error) => {
        self.mapping_warning = Some(error.to_string());
        return Ok(());
      }
    };
    let message = note_message(note, pitch);
    let index = usize::from(note.instrument.0);
    let auto_stop = instruments.auto_stop_note(note.instrument);
    let is_note_on = message[0] == (MIDI_NOTE_ON | MIDI_CHANNEL);
    if auto_stop && is_note_on {
      self.stop_previous_note(index, midi)?;
    }

    // Previews always select the program; playback avoids redundant changes.
    self.select_program(program, midi, preview)?;
    midi.send(&message)?;
    if auto_stop {
      if is_note_on {
        self.sounding[index] = Some((program, message[1]));
      } else if self.sounding[index] == Some((program, message[1])) {
        // An explicit note-off only clears the matching sounding note.
        self.sounding[index] = None;
      }
    }
    Ok(())
  }
}

/// The caller must select the instrument before sending either kind of note message.
fn note_message(note: &Note, pitch: u8) -> [u8; 3] {
  let velocity = note.midi_velocity();
  let status = if velocity == 0 {
    MIDI_NOTE_OFF
  } else {
    MIDI_NOTE_ON
  };
  [status | MIDI_CHANNEL, pitch, velocity]
}

fn row_duration(bpm: NonZeroU8, rows_per_beat: NonZeroU8) -> Duration {
  Duration::from_secs(60).div_f64(bpm.get() as f64 * f64::from(rows_per_beat.get()))
}

fn pattern_at(song: &AppState, sequence_index: usize) -> Result<&Pattern> {
  let title = song
    .sequence()
    .titles
    .get(sequence_index)
    .ok_or_else(|| anyhow::anyhow!("Player sequence index is out of bounds"))?;
  song
    .patterns()
    .iter()
    .find(|pattern| pattern.title == *title)
    .ok_or_else(|| anyhow::anyhow!("Pattern not found: {title}"))
}

fn current_pattern<'a>(song: &'a AppState, player: &PlayerState) -> Result<&'a Pattern> {
  pattern_at(song, player.sequence_index)
}

impl Timeline {
  /// Builds row boundaries and note events for every playable sequence title.
  ///
  /// Effects are applied in track order before the affected row's duration is calculated, so
  /// later tracks override earlier effects in the same row. Returns an error if a playable
  /// sequence title does not name a pattern.
  fn from_song(song: &AppState) -> Result<Self> {
    let last_song_index = song
      .sequence()
      .end_of_song
      .min(song.sequence().titles.len() - 1);
    let (loop_start, loop_end) = song.sequence().loop_region.unwrap_or((0, last_song_index));
    if loop_start > loop_end || loop_end > last_song_index {
      bail!("Loop region is outside the playable song");
    }
    let mut bpm = song.initial_bpm();
    let mut start_time = Duration::ZERO;
    let mut rows = Vec::with_capacity(last_song_index + 1);
    let mut notes = Vec::new();

    for sequence_index in 0..=last_song_index {
      let pattern = pattern_at(song, sequence_index)?;
      let mut pattern_rows = Vec::with_capacity(pattern.num_rows.get());

      for row_index in 0..pattern.num_rows.get() {
        for track in &pattern.tracks {
          if let Some(Effect::Song(SongEffect::SetTempo(new_bpm))) = track
            .notes
            .get(row_index)
            .and_then(Option::as_ref)
            .and_then(Slot::effect)
          {
            bpm = NonZeroU8::new(Effect::TEMPO_BASE + new_bpm.get()).unwrap();
          }
        }

        let duration = row_duration(bpm, pattern.rows_per_beat);
        for (track_index, track) in pattern.tracks.iter().enumerate() {
          if let Some(note) = track
            .notes
            .get(row_index)
            .and_then(Option::as_ref)
            .and_then(Slot::note)
          {
            let delay = match note.effect {
              Some(Effect::Note(NoteEffect::Delay(delay))) => i128::from(delay.get()),
              Some(Effect::Note(NoteEffect::Advance(delay))) => -i128::from(delay.get()),
              _ => 0,
            };
            notes.push(NoteEvent {
              time: Self::duration_nanos(start_time) + Self::duration_nanos(duration) * delay / 100,
              sequence_index,
              row_index,
              track_index,
            });
          }
        }
        pattern_rows.push(TimelineRow {
          start_time,
          duration,
        });
        start_time += duration;
      }

      rows.push(pattern_rows);
    }

    notes.sort_by_key(|event| {
      (
        event.time,
        event.sequence_index,
        event.row_index,
        event.track_index,
      )
    });

    let last_loop_row = rows[loop_end].last().unwrap();
    let loop_duration =
      last_loop_row.start_time + last_loop_row.duration - rows[loop_start][0].start_time;
    Ok(Self {
      rows,
      notes,
      duration: start_time,
      loop_start,
      loop_end,
      loop_duration,
    })
  }

  fn duration_nanos(duration: Duration) -> i128 {
    i128::from(duration.as_secs()) * 1_000_000_000 + i128::from(duration.subsec_nanos())
  }

  fn in_loop(&self, sequence_index: usize) -> bool {
    (self.loop_start..=self.loop_end).contains(&sequence_index)
  }

  fn row(&self, player: &PlayerState) -> Result<&TimelineRow> {
    self
      .rows
      .get(player.sequence_index)
      .and_then(|rows| rows.get(player.row_index))
      .ok_or_else(|| anyhow::anyhow!("Player position is out of bounds for playback timeline"))
  }
}

/// Clamps the playback cursor to the playable sequence and row ranges.
///
/// Resets the cursor to the beginning when the selected pattern cannot be found.
fn normalize_position(song: &AppState, player: &mut PlayerState) {
  let last_song_index = song
    .sequence()
    .end_of_song
    .min(song.sequence().titles.len() - 1);
  player.sequence_index = player.sequence_index.min(last_song_index);
  match current_pattern(song, player) {
    Ok(pattern) => {
      player.row_index = player.row_index.min(pattern.num_rows.get() - 1);
    }
    Err(_) => {
      player.sequence_index = 0;
      player.row_index = 0;
    }
  }
}

fn advance_position(
  song: &AppState,
  player: &mut PlayerState,
  loop_start: usize,
  loop_end: usize,
) -> Result<()> {
  let num_rows = current_pattern(song, player)?.num_rows.get();
  if player.row_index + 1 < num_rows {
    player.row_index += 1;
  } else {
    let last_song_index = song
      .sequence()
      .end_of_song
      .min(song.sequence().titles.len() - 1);
    player.sequence_index = if player.sequence_index == loop_end {
      loop_start
    } else if player.sequence_index >= last_song_index {
      0
    } else {
      player.sequence_index + 1
    };
    player.row_index = 0;
  }
  Ok(())
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::state::edit::{Command, InstrumentStateEdit};
  use crate::state::instruments::{InstrumentIndex, InstrumentState};
  use crate::state::minimal_song;
  use crate::state::pattern::{Note, Octave, Semitone, Track, Velocity};
  use crate::utils::TwoDigits;

  struct RecordingMidiSink(Vec<Vec<u8>>);

  impl MidiSink for RecordingMidiSink {
    fn send(&mut self, message: &[u8]) -> Result<()> {
      self.0.push(message.to_vec());
      Ok(())
    }
  }

  fn test_note(effect: Option<Effect>) -> Note {
    Note {
      octave: Octave(3),
      semitone: Semitone(0),
      instrument: InstrumentIndex(0),
      velocity: Velocity(50),
      effect,
    }
  }

  fn pitched_note(semitone: u8, instrument: u8, delay: Option<i8>) -> Slot {
    let mut note = test_note(delay.map(delay_effect));
    note.semitone = Semitone(semitone);
    note.instrument = InstrumentIndex(instrument);
    Slot::Note(note)
  }

  fn assert_mapping_warning(player: &mut Player, message: &str) {
    let warning = player
      .take_mapping_warning()
      .expect("expected mapping warning");
    assert!(warning.contains(message), "unexpected warning: {warning}");
  }

  fn set_instrument_state(state: &mut AppState, index: u8, value: InstrumentState) {
    state
      .execute(Command::EditInstrumentState {
        index: InstrumentIndex(index),
        edit: InstrumentStateEdit::Set(value),
      })
      .unwrap();
  }

  fn delay_effect(value: i8) -> Effect {
    let magnitude = TwoDigits::new(value.unsigned_abs()).unwrap();
    if value < 0 {
      Effect::Note(NoteEffect::Advance(magnitude))
    } else {
      Effect::Note(NoteEffect::Delay(magnitude))
    }
  }

  /// Five one-row patterns with distinct pitches; each row lasts 125 ms.
  fn song_with_distinct_patterns() -> AppState {
    let mut state = minimal_song();
    state.test_patterns_mut()[0].tracks.push(Track {
      notes: vec![Some(pitched_note(0, 1, None))],
    });
    for index in 1..5 {
      let mut pattern = state.patterns()[0].clone();
      pattern.title = format!("Pattern {index}");
      pattern.tracks[0].notes[0] = Some(pitched_note(index, 1, None));
      state.test_sequence_mut().titles.push(pattern.title.clone());
      state.test_patterns_mut().push(pattern);
    }
    state.test_sequence_mut().end_of_song = 4;
    state
  }

  #[test]
  fn loop_region_schedules_intro_and_early_notes_without_playing_the_outro() {
    let mut state = song_with_distinct_patterns();
    state.test_sequence_mut().loop_region = Some((1, 2));
    state.test_patterns_mut()[1].tracks[0].notes[0] = Some(pitched_note(1, 1, Some(-20)));
    let now = Instant::now();
    let mut player = Player::default();
    let mut midi = RecordingMidiSink(Vec::new());
    player.start(&state, &mut midi, now).unwrap();

    // The loop-start note is advanced by 25 ms and sounds before the 375 ms wrap.
    player
      .tick(&state, &mut midi, now + Duration::from_millis(350))
      .unwrap();
    assert_eq!(
      (player.state().sequence_index, player.state().row_index),
      (2, 0)
    );
    assert_eq!(
      midi.0,
      vec![
        vec![MIDI_PROGRAM_CHANGE, 1],
        vec![MIDI_NOTE_ON, 36, 64],
        vec![MIDI_NOTE_ON, 37, 64],
        vec![MIDI_NOTE_ON, 38, 64],
        vec![MIDI_NOTE_ON, 37, 64],
      ]
    );
    player
      .tick(&state, &mut midi, now + Duration::from_millis(625))
      .unwrap();
    assert_eq!(
      (player.state().sequence_index, player.state().row_index),
      (1, 0)
    );
    assert_eq!(player.state().time, Duration::from_millis(125));
    assert_eq!(
      &midi.0[5..],
      &[vec![MIDI_NOTE_ON, 38, 64], vec![MIDI_NOTE_ON, 37, 64]]
    );
  }

  #[test]
  fn single_pattern_loop_waits_for_last_row_and_repeats_delayed_notes() {
    let mut state = song_with_distinct_patterns();
    state.test_sequence_mut().loop_region = Some((4, 4));
    state.test_sequence_mut().focus_index = 4;
    state.focus.row_index = 1;
    state.test_patterns_mut()[4].num_rows = std::num::NonZero::new(2).unwrap();
    state.test_patterns_mut()[4].tracks[0].notes = vec![
      Some(pitched_note(4, 1, Some(40))),
      Some(pitched_note(5, 1, None)),
    ];
    let now = Instant::now();
    let mut player = Player::default();
    let mut midi = RecordingMidiSink(Vec::new());
    player.start(&state, &mut midi, now).unwrap();
    // The 40% delay places the first-row note 50 ms after the wrap at 125 ms.
    player
      .tick(&state, &mut midi, now + Duration::from_millis(175))
      .unwrap();
    assert_eq!(
      (player.state().sequence_index, player.state().row_index),
      (4, 0)
    );
    assert_eq!(
      midi.0,
      vec![
        vec![MIDI_PROGRAM_CHANGE, 1],
        vec![MIDI_NOTE_ON, 41, 64],
        vec![MIDI_NOTE_ON, 40, 64],
      ]
    );
    player
      .tick(&state, &mut midi, now + Duration::from_millis(425))
      .unwrap();
    assert_eq!(
      (player.state().sequence_index, player.state().row_index),
      (4, 0)
    );
    assert_eq!(
      &midi.0[3..],
      &[vec![MIDI_NOTE_ON, 41, 64], vec![MIDI_NOTE_ON, 40, 64]]
    );
  }

  #[test]
  fn starting_and_seeking_after_loop_region_play_to_song_end_before_looping() {
    let mut state = song_with_distinct_patterns();
    state.test_sequence_mut().loop_region = Some((1, 2));
    state.test_sequence_mut().focus_index = 3;
    let now = Instant::now();
    let mut player = Player::default();
    let mut midi = RecordingMidiSink(Vec::new());
    player.start(&state, &mut midi, now).unwrap();
    assert_eq!(
      (player.state().sequence_index, player.state().row_index),
      (3, 0)
    );

    // Starting at pattern 3 visits 3, 4, 0, 1, 2, then returns to 1.
    player
      .tick(&state, &mut midi, now + Duration::from_millis(625))
      .unwrap();
    assert_eq!(
      (player.state().sequence_index, player.state().row_index),
      (1, 0)
    );
    assert_eq!(
      midi.0,
      vec![
        vec![MIDI_PROGRAM_CHANGE, 1],
        vec![MIDI_NOTE_ON, 39, 64],
        vec![MIDI_NOTE_ON, 40, 64],
        vec![MIDI_NOTE_ON, 36, 64],
        vec![MIDI_NOTE_ON, 37, 64],
        vec![MIDI_NOTE_ON, 38, 64],
        vec![MIDI_NOTE_ON, 37, 64],
      ]
    );

    // Jump through pattern 2 to pattern 3, rebuilding the same initial path.
    player
      .next_pattern(&state, &mut midi, now + Duration::from_millis(650))
      .unwrap();
    player
      .next_pattern(&state, &mut midi, now + Duration::from_millis(675))
      .unwrap();
    player
      .tick(&state, &mut midi, now + Duration::from_millis(1_300))
      .unwrap();
    assert_eq!(
      &midi.0[7..],
      &[
        vec![MIDI_NOTE_ON, 38, 64],
        vec![MIDI_NOTE_ON, 39, 64],
        vec![MIDI_NOTE_ON, 40, 64],
        vec![MIDI_NOTE_ON, 36, 64],
        vec![MIDI_NOTE_ON, 37, 64],
        vec![MIDI_NOTE_ON, 38, 64],
        vec![MIDI_NOTE_ON, 37, 64],
      ]
    );
  }

  #[test]
  fn starting_inside_loop_repeats_only_the_selected_region() {
    let mut state = song_with_distinct_patterns();
    state.test_sequence_mut().loop_region = Some((1, 2));
    state.test_sequence_mut().focus_index = 2;
    let now = Instant::now();
    let mut player = Player::default();
    let mut midi = RecordingMidiSink(Vec::new());
    player.start(&state, &mut midi, now).unwrap();
    player
      .tick(&state, &mut midi, now + Duration::from_millis(375))
      .unwrap();
    assert_eq!(
      (player.state().sequence_index, player.state().row_index),
      (1, 0)
    );
    assert_eq!(
      midi.0,
      vec![
        vec![MIDI_PROGRAM_CHANGE, 1],
        vec![MIDI_NOTE_ON, 38, 64],
        vec![MIDI_NOTE_ON, 37, 64],
        vec![MIDI_NOTE_ON, 38, 64],
        vec![MIDI_NOTE_ON, 37, 64],
      ]
    );
  }

  #[test]
  fn invalid_loop_regions_fail_to_start() {
    let mut state = song_with_distinct_patterns();
    for region in [(2, 1), (1, 5)] {
      state.test_sequence_mut().loop_region = Some(region);
      let mut player = Player::default();
      assert!(
        player
          .start(&state, &mut SilentMidiSink, Instant::now())
          .is_err()
      );
    }
  }

  /// Jumps stay within the playable sequence. Previous and restart select row
  /// zero, while a blocked next jump preserves the current row.
  #[test]
  fn jumps_respect_song_boundaries() {
    let end_of_song = 2;
    for sequence_index in 0..=end_of_song {
      for row_index in [0, 1] {
        let mut player = PlayerState {
          sequence_index,
          row_index,
          ..Default::default()
        };
        player.restart();
        assert_eq!((player.sequence_index, player.row_index), (0, 0));

        player.sequence_index = sequence_index;
        player.row_index = row_index;
        player.previous_pattern();
        assert_eq!(
          (player.sequence_index, player.row_index),
          (sequence_index.saturating_sub(1), 0)
        );

        player.sequence_index = sequence_index;
        player.row_index = row_index;
        player.next_pattern(end_of_song);
        let expected = if sequence_index == end_of_song {
          (sequence_index, row_index)
        } else {
          (sequence_index + 1, 0)
        };
        assert_eq!((player.sequence_index, player.row_index), expected);
      }
    }
  }

  /// Seeking must discard the old delayed note, play overdue target notes, and
  /// schedule later target notes relative to the jump rather than the original start.
  #[test]
  fn jump_reschedules_delayed_and_early_notes() {
    let mut state = minimal_song();
    state.test_patterns_mut()[0].num_rows = std::num::NonZero::new(2).unwrap();
    state.test_patterns_mut()[0].tracks.push(Track {
      notes: vec![Some(pitched_note(0, 1, Some(90)))],
    });
    let mut target = state.patterns()[0].clone();
    target.title = "Target".to_owned();
    target.tracks[0].notes = vec![
      Some(pitched_note(4, 2, Some(-30))),
      Some(pitched_note(5, 2, Some(30))),
    ];
    state.test_patterns_mut().push(target);
    state.test_sequence_mut().titles.push("Target".to_owned());
    state.test_sequence_mut().end_of_song = 1;
    let start = Instant::now();
    let jump = start + Duration::from_millis(25);
    let mut player = Player::default();
    let mut midi = RecordingMidiSink(Vec::new());
    player.start(&state, &mut midi, start).unwrap();

    // The target's early first note is due immediately at the new position.
    player.next_pattern(&state, &mut midi, jump).unwrap();
    assert_eq!(player.state().time, Duration::from_millis(250));
    assert_eq!(
      midi.0,
      vec![vec![MIDI_PROGRAM_CHANGE, 2], vec![MIDI_NOTE_ON, 40, 64]]
    );
    assert_eq!(
      player.next_deadline(),
      Some(jump + Duration::from_millis(125))
    );

    // The abandoned source note would have played at start + 112.5 ms.
    player
      .tick(&state, &mut midi, start + Duration::from_millis(113))
      .unwrap();
    assert_eq!(midi.0.len(), 2);
    player
      .tick(&state, &mut midi, jump + Duration::from_micros(162_500))
      .unwrap();
    assert_eq!(player.state().row_index, 1);
    assert_eq!(midi.0.last(), Some(&vec![MIDI_NOTE_ON, 41, 64]));
  }

  /// A blocked next-pattern jump must not replay the current row or postpone its deadline.
  #[test]
  fn blocked_next_jump_preserves_active_playback_schedule() {
    let mut state = minimal_song();
    state.test_patterns_mut()[0].tracks.push(Track {
      notes: vec![Some(pitched_note(0, 1, Some(90)))],
    });
    let start = Instant::now();
    let mut player = Player::default();
    let mut midi = RecordingMidiSink(Vec::new());
    player.start(&state, &mut midi, start).unwrap();
    let deadline = player.next_deadline();

    player
      .next_pattern(&state, &mut midi, start + Duration::from_millis(50))
      .unwrap();
    assert_eq!(player.next_deadline(), deadline);
    assert!(midi.0.is_empty());
    player.tick(&state, &mut midi, deadline.unwrap()).unwrap();
    assert_eq!(
      midi.0,
      vec![vec![MIDI_PROGRAM_CHANGE, 1], vec![MIDI_NOTE_ON, 36, 64]]
    );
  }

  /// Restart must replay the first row even if the cursor is already there.
  #[test]
  fn restart_replays_the_current_first_row() {
    let mut state = minimal_song();
    state.test_patterns_mut()[0].tracks.push(Track {
      notes: vec![Some(pitched_note(0, 1, None))],
    });
    let start = Instant::now();
    let restart = start + Duration::from_millis(50);
    let mut player = Player::default();
    let mut midi = RecordingMidiSink(Vec::new());
    player.start(&state, &mut midi, start).unwrap();

    player.restart(&state, &mut midi, restart).unwrap();

    assert_eq!(
      midi.0,
      vec![
        vec![MIDI_PROGRAM_CHANGE, 1],
        vec![MIDI_NOTE_ON, 36, 64],
        vec![MIDI_NOTE_ON, 36, 64],
      ]
    );
    assert_eq!(
      player.next_deadline(),
      Some(restart + Duration::from_millis(125))
    );
  }

  #[test]
  fn playback_dispatches_notes_at_deadlines_without_advancing_the_row() {
    let mut state = minimal_song();
    state.test_patterns_mut()[0].num_rows = std::num::NonZero::new(2).unwrap();
    state.test_patterns_mut()[0].tracks = vec![
      Track {
        notes: vec![
          Some(pitched_note(0, 1, None)),
          Some(pitched_note(1, 1, Some(30))),
        ],
      },
      Track {
        notes: vec![None, Some(pitched_note(2, 2, Some(-90)))],
      },
      Track {
        notes: vec![
          Some(pitched_note(3, 3, Some(90))),
          Some(pitched_note(4, 3, Some(0))),
        ],
      },
    ];
    let now = Instant::now();
    let mut player = Player::default();
    let mut midi = RecordingMidiSink(Vec::new());
    player.start(&state, &mut midi, now).unwrap();
    assert_eq!(
      midi.0,
      vec![vec![MIDI_PROGRAM_CHANGE, 1], vec![MIDI_NOTE_ON, 36, 64]]
    );
    assert_eq!(
      player.next_deadline(),
      Some(now + Duration::from_micros(12_500))
    );

    player
      .tick(&state, &mut midi, now + Duration::from_micros(12_499))
      .unwrap();
    assert_eq!(midi.0.len(), 2);
    player
      .tick(&state, &mut midi, now + Duration::from_micros(12_500))
      .unwrap();
    assert_eq!(player.state().row_index, 0);
    assert_eq!(player.state().time, Duration::ZERO);
    assert_eq!(
      &midi.0[2..],
      &[vec![MIDI_PROGRAM_CHANGE, 2], vec![MIDI_NOTE_ON, 38, 64]]
    );
    assert_eq!(
      player.next_deadline(),
      Some(now + Duration::from_micros(112_500))
    );

    player
      .tick(&state, &mut midi, now + Duration::from_micros(112_500))
      .unwrap();
    assert_eq!(
      &midi.0[4..],
      &[vec![MIDI_PROGRAM_CHANGE, 3], vec![MIDI_NOTE_ON, 39, 64]]
    );
    assert_eq!(player.state().row_index, 0);
    assert_eq!(
      player.next_deadline(),
      Some(now + Duration::from_millis(125))
    );

    player
      .tick(&state, &mut midi, now + Duration::from_millis(125))
      .unwrap();
    assert_eq!(player.state().row_index, 1);
    assert_eq!(player.state().time, Duration::from_millis(125));
    assert_eq!(&midi.0[6..], &[vec![MIDI_NOTE_ON, 40, 64]]);
    assert_eq!(
      player.next_deadline(),
      Some(now + Duration::from_micros(162_500))
    );

    player
      .tick(&state, &mut midi, now + Duration::from_micros(162_500))
      .unwrap();
    assert_eq!(
      &midi.0[7..],
      &[vec![MIDI_PROGRAM_CHANGE, 1], vec![MIDI_NOTE_ON, 37, 64]]
    );
  }

  #[test]
  fn late_ticks_process_all_events_in_time_and_track_order() {
    let mut state = minimal_song();
    state.test_patterns_mut()[0].num_rows = std::num::NonZero::new(2).unwrap();
    state.test_patterns_mut()[0].tracks = vec![
      Track {
        notes: vec![
          Some(pitched_note(0, 1, Some(30))),
          Some(pitched_note(1, 1, None)),
        ],
      },
      Track {
        notes: vec![
          Some(pitched_note(2, 2, Some(30))),
          Some(pitched_note(3, 2, None)),
        ],
      },
      Track {
        notes: vec![Some(pitched_note(4, 2, Some(10)))],
      },
    ];
    let now = Instant::now();
    let mut player = Player::default();
    let mut midi = RecordingMidiSink(Vec::new());
    player.start(&state, &mut midi, now).unwrap();
    assert!(midi.0.is_empty());

    player
      .tick(&state, &mut midi, now + Duration::from_millis(130))
      .unwrap();
    assert_eq!(player.state().row_index, 1);
    assert_eq!(player.state().time, Duration::from_millis(125));
    assert_eq!(
      midi.0,
      vec![
        vec![MIDI_PROGRAM_CHANGE, 2],
        vec![MIDI_NOTE_ON, 40, 64],
        vec![MIDI_PROGRAM_CHANGE, 1],
        vec![MIDI_NOTE_ON, 36, 64],
        vec![MIDI_PROGRAM_CHANGE, 2],
        vec![MIDI_NOTE_ON, 38, 64],
        vec![MIDI_PROGRAM_CHANGE, 1],
        vec![MIDI_NOTE_ON, 37, 64],
        vec![MIDI_PROGRAM_CHANGE, 2],
        vec![MIDI_NOTE_ON, 39, 64],
      ]
    );
    assert_eq!(
      player.next_deadline(),
      Some(now + Duration::from_millis(250))
    );
  }

  #[test]
  fn early_first_row_note_repeats_before_one_row_loop_boundaries() {
    let mut state = minimal_song();
    state.test_patterns_mut()[0].tracks.push(Track {
      notes: vec![Some(pitched_note(0, 1, Some(-90)))],
    });
    let now = Instant::now();
    let mut player = Player::default();
    let mut midi = RecordingMidiSink(Vec::new());
    player.start(&state, &mut midi, now).unwrap();
    assert_eq!(midi.0.len(), 2);
    assert_eq!(
      player.next_deadline(),
      Some(now + Duration::from_micros(12_500))
    );
    player
      .tick(&state, &mut midi, now + Duration::from_micros(137_500))
      .unwrap();
    assert_eq!(
      midi.0,
      vec![
        vec![MIDI_PROGRAM_CHANGE, 1],
        vec![MIDI_NOTE_ON, 36, 64],
        vec![MIDI_NOTE_ON, 36, 64],
        vec![MIDI_NOTE_ON, 36, 64],
      ]
    );
    assert_eq!(player.state().row_index, 0);
    assert_eq!(
      player.next_deadline(),
      Some(now + Duration::from_millis(250))
    );
  }

  #[test]
  fn repeated_pattern_occurrences_and_loops_each_play_once() {
    let mut state = minimal_song();
    state.test_patterns_mut()[0].tracks.push(Track {
      notes: vec![Some(pitched_note(0, 1, Some(30)))],
    });
    state.test_sequence_mut().titles.push("Pattern".to_owned());
    state.test_sequence_mut().end_of_song = 1;
    let now = Instant::now();
    let mut player = Player::default();
    let mut midi = RecordingMidiSink(Vec::new());
    player.start(&state, &mut midi, now).unwrap();
    assert_eq!(
      player.next_deadline(),
      Some(now + Duration::from_micros(37_500))
    );

    player
      .tick(&state, &mut midi, now + Duration::from_micros(37_499))
      .unwrap();
    assert!(midi.0.is_empty());
    player
      .tick(&state, &mut midi, now + Duration::from_millis(540))
      .unwrap();
    assert_eq!(
      midi.0,
      vec![
        vec![MIDI_PROGRAM_CHANGE, 1],
        vec![MIDI_NOTE_ON, 36, 64],
        vec![MIDI_NOTE_ON, 36, 64],
        vec![MIDI_NOTE_ON, 36, 64],
        vec![MIDI_NOTE_ON, 36, 64],
        vec![MIDI_NOTE_ON, 36, 64],
      ]
    );
    assert_eq!(player.state().sequence_index, 0);
    assert_eq!(player.state().time, Duration::ZERO);
    assert_eq!(
      player.next_deadline(),
      Some(now + Duration::from_millis(625))
    );
  }

  #[test]
  fn stopping_discards_pending_delayed_notes() {
    let mut state = minimal_song();
    state.test_patterns_mut()[0].tracks.push(Track {
      notes: vec![Some(pitched_note(0, 1, Some(90)))],
    });
    let now = Instant::now();
    let mut player = Player::default();
    let mut midi = RecordingMidiSink(Vec::new());
    player.start(&state, &mut midi, now).unwrap();
    player.stop();

    assert!(player.next_deadline().is_none());
    assert!(
      player
        .tick(&state, &mut midi, now + Duration::from_secs(1))
        .is_err()
    );
    assert!(midi.0.is_empty());
  }

  #[test]
  fn past_early_note_from_next_loop_is_not_clamped_on_mid_song_start() {
    let mut state = minimal_song();
    state.test_patterns_mut()[0].rows_per_beat = NonZeroU8::new(1).unwrap();
    state.test_patterns_mut()[0].tracks.push(Track {
      notes: vec![Some(pitched_note(0, 1, Some(-90)))],
    });
    let mut short_pattern = state.patterns()[0].clone();
    short_pattern.title = "Short".to_owned();
    short_pattern.num_rows = std::num::NonZero::new(20).unwrap();
    short_pattern.rows_per_beat = NonZeroU8::new(16).unwrap();
    short_pattern.tracks.clear();
    state.test_patterns_mut().push(short_pattern);
    state.test_sequence_mut().titles.push("Short".to_owned());
    state.test_sequence_mut().end_of_song = 1;
    state.test_sequence_mut().focus_index = 1;
    state.focus.row_index = 19;
    let now = Instant::now();
    let mut player = Player::default();
    let mut midi = RecordingMidiSink(Vec::new());
    player.start(&state, &mut midi, now).unwrap();
    assert!(midi.0.is_empty());

    player
      .tick(&state, &mut midi, now + Duration::from_micros(706_249))
      .unwrap();
    assert!(midi.0.is_empty());
    assert_eq!(
      player.next_deadline(),
      Some(now + Duration::from_micros(706_250))
    );
    player
      .tick(&state, &mut midi, now + Duration::from_micros(706_250))
      .unwrap();
    assert_eq!(
      midi.0,
      vec![vec![MIDI_PROGRAM_CHANGE, 1], vec![MIDI_NOTE_ON, 36, 64]]
    );
  }

  #[test]
  fn starting_mid_song_clamps_future_rows_without_replaying_earlier_rows() {
    let mut state = minimal_song();
    state.test_patterns_mut()[0].num_rows = std::num::NonZero::new(3).unwrap();
    state.test_patterns_mut()[0].tracks = vec![
      Track {
        notes: vec![
          Some(pitched_note(0, 1, None)),
          Some(pitched_note(1, 1, Some(-90))),
        ],
      },
      Track {
        notes: vec![
          None,
          Some(pitched_note(2, 2, Some(90))),
          Some(pitched_note(3, 2, Some(-90))),
        ],
      },
    ];
    state.focus.row_index = 1;
    let now = Instant::now();
    let mut player = Player::default();
    let mut midi = RecordingMidiSink(Vec::new());
    player.start(&state, &mut midi, now).unwrap();
    assert_eq!(
      midi.0,
      vec![vec![MIDI_PROGRAM_CHANGE, 1], vec![MIDI_NOTE_ON, 37, 64]]
    );
    assert_eq!(
      player.next_deadline(),
      Some(now + Duration::from_micros(12_500))
    );
    player
      .tick(&state, &mut midi, now + Duration::from_micros(112_500))
      .unwrap();
    assert_eq!(
      &midi.0[2..],
      &[
        vec![MIDI_PROGRAM_CHANGE, 2],
        vec![MIDI_NOTE_ON, 39, 64],
        vec![MIDI_NOTE_ON, 38, 64],
      ]
    );
    assert_eq!(player.state().row_index, 1);
    player.stop();
    assert!(player.next_deadline().is_none());
  }

  #[test]
  fn early_note_can_cross_multiple_rows_and_a_pattern_boundary() {
    let mut state = minimal_song();
    state.test_patterns_mut()[0].num_rows = std::num::NonZero::new(20).unwrap();
    state.test_patterns_mut()[0].rows_per_beat = NonZeroU8::new(16).unwrap();
    let mut long_pattern = state.patterns()[0].clone();
    long_pattern.title = "Long".to_owned();
    long_pattern.num_rows = std::num::NonZero::new(1).unwrap();
    long_pattern.rows_per_beat = NonZeroU8::new(1).unwrap();
    long_pattern.tracks.push(Track {
      notes: vec![Some(pitched_note(4, 1, Some(-90)))],
    });
    state.test_patterns_mut().push(long_pattern);
    state.test_sequence_mut().titles.push("Long".to_owned());
    state.test_sequence_mut().end_of_song = 1;

    let now = Instant::now();
    let mut player = Player::default();
    let mut midi = RecordingMidiSink(Vec::new());
    player.start(&state, &mut midi, now).unwrap();
    player
      .tick(&state, &mut midi, now + Duration::from_micros(174_999))
      .unwrap();
    assert!(midi.0.is_empty());
    assert_eq!(player.state().row_index, 5);
    assert_eq!(
      player.next_deadline(),
      Some(now + Duration::from_millis(175))
    );
    player
      .tick(&state, &mut midi, now + Duration::from_millis(175))
      .unwrap();
    assert_eq!(
      midi.0,
      vec![vec![MIDI_PROGRAM_CHANGE, 1], vec![MIDI_NOTE_ON, 40, 64]]
    );
    assert_eq!(player.state().sequence_index, 0);
    assert_eq!(player.state().row_index, 5);
    player
      .tick(&state, &mut midi, now + Duration::from_millis(625))
      .unwrap();
    assert_eq!(player.state().sequence_index, 1);
    assert_eq!(midi.0.len(), 2);
    player
      .tick(&state, &mut midi, now + Duration::from_millis(1_300))
      .unwrap();
    assert_eq!(midi.0.len(), 3);
    assert_eq!(midi.0[2], vec![MIDI_NOTE_ON, 40, 64]);
  }

  #[test]
  fn starting_mid_song_clamps_a_later_pattern_note_that_is_already_due() {
    let mut state = minimal_song();
    state.test_patterns_mut()[0].num_rows = std::num::NonZero::new(20).unwrap();
    state.test_patterns_mut()[0].rows_per_beat = NonZeroU8::new(16).unwrap();
    state.test_patterns_mut()[0].tracks.push(Track {
      notes: vec![Some(pitched_note(0, 1, None))],
    });
    let mut long_pattern = state.patterns()[0].clone();
    long_pattern.title = "Long".to_owned();
    long_pattern.num_rows = std::num::NonZero::new(1).unwrap();
    long_pattern.rows_per_beat = NonZeroU8::new(1).unwrap();
    long_pattern.tracks[0].notes = vec![Some(pitched_note(4, 2, Some(-90)))];
    state.test_patterns_mut().push(long_pattern);
    state.test_sequence_mut().titles.push("Long".to_owned());
    state.test_sequence_mut().end_of_song = 1;
    state.focus.row_index = 19;

    let now = Instant::now();
    let mut player = Player::default();
    let mut midi = RecordingMidiSink(Vec::new());
    player.start(&state, &mut midi, now).unwrap();
    assert_eq!(
      midi.0,
      vec![vec![MIDI_PROGRAM_CHANGE, 2], vec![MIDI_NOTE_ON, 40, 64]]
    );
    assert_eq!(player.state().sequence_index, 0);
    assert_eq!(player.state().row_index, 19);
    assert_eq!(
      player.next_deadline(),
      Some(now + Duration::from_micros(31_250))
    );
  }

  #[test]
  fn timeline_schedules_delays_after_all_row_tempo_effects() {
    let mut state = minimal_song();
    let effects = [
      Some(Effect::Note(NoteEffect::Advance(
        TwoDigits::new(90).unwrap(),
      ))),
      None,
      Some(Effect::Note(NoteEffect::Delay(TwoDigits::new(0).unwrap()))),
      Some(Effect::Note(NoteEffect::Delay(TwoDigits::new(90).unwrap()))),
      Some(Effect::Song(SongEffect::SetTempo(
        TwoDigits::new(0).unwrap(),
      ))),
      Some(Effect::Song(SongEffect::SetTempo(
        TwoDigits::new(50).unwrap(),
      ))),
      Some(Effect::Note(NoteEffect::Advance(
        TwoDigits::new(30).unwrap(),
      ))),
      Some(Effect::Note(NoteEffect::Delay(TwoDigits::new(30).unwrap()))),
    ];
    state.test_patterns_mut()[0].tracks = effects
      .into_iter()
      .map(|effect| Track {
        notes: vec![Some(Slot::Note(test_note(effect)))],
      })
      .collect();

    let timeline = Timeline::from_song(&state).unwrap();
    assert_eq!(timeline.rows[0][0].start_time, Duration::ZERO);
    assert_eq!(timeline.rows[0][0].duration, Duration::from_millis(100));
    assert_eq!(
      timeline.notes,
      [
        (-90_000_000, 0),
        (-30_000_000, 6),
        (0, 1),
        (0, 2),
        (0, 4),
        (0, 5),
        (30_000_000, 7),
        (90_000_000, 3),
      ]
      .map(|(time, track_index)| NoteEvent {
        time,
        sequence_index: 0,
        row_index: 0,
        track_index,
      })
    );
  }

  #[test]
  fn effect_only_tempo_changes_timing_without_scheduling_midi_notes() {
    let mut state = minimal_song();
    state.test_patterns_mut()[0].num_rows = std::num::NonZero::new(2).unwrap();
    // The last tempo in track order wins (120 BPM, or 125 ms per row).
    state.test_patterns_mut()[0].tracks = vec![
      Track {
        notes: vec![Some(Slot::OnlyEffect(Effect::Song(SongEffect::SetTempo(
          TwoDigits::new(0).unwrap(),
        ))))],
      },
      Track {
        notes: vec![
          Some(Slot::Note(test_note(Some(Effect::Song(
            SongEffect::SetTempo(TwoDigits::new(50).unwrap()),
          ))))),
          Some(Slot::OnlyEffect(Effect::Note(NoteEffect::Delay(
            TwoDigits::new(30).unwrap(),
          )))),
        ],
      },
      Track {
        notes: vec![
          Some(Slot::OnlyEffect(Effect::Song(SongEffect::SetTempo(
            TwoDigits::new(20).unwrap(),
          )))),
          Some(Slot::OnlyEffect(Effect::Note(NoteEffect::Advance(
            TwoDigits::new(30).unwrap(),
          )))),
        ],
      },
    ];
    let timeline = Timeline::from_song(&state).unwrap();
    assert_eq!(timeline.rows[0][0].duration, Duration::from_millis(125));
    assert_eq!(timeline.rows[0][1].duration, Duration::from_millis(125));
    assert_eq!(timeline.notes.len(), 1);
    assert_eq!(timeline.notes[0].track_index, 1);
    let mut midi = RecordingMidiSink(Vec::new());
    let now = Instant::now();
    let mut player = Player::default();
    player.start(&state, &mut midi, now).unwrap();
    // The second row contains delay and advance effects, but no notes to play.
    player
      .tick(&state, &mut midi, now + Duration::from_millis(125))
      .unwrap();
    assert_eq!(
      midi.0,
      vec![vec![MIDI_PROGRAM_CHANGE, 0], vec![MIDI_NOTE_ON, 36, 64]]
    );
  }

  #[test]
  fn timeline_schedules_delays_in_single_percent_increments() {
    let mut state = minimal_song();
    state.test_patterns_mut()[0].tracks = [
      delay_effect(-99),
      delay_effect(-1),
      Effect::Note(NoteEffect::Advance(TwoDigits::new(0).unwrap())),
      delay_effect(0),
      delay_effect(1),
      delay_effect(99),
    ]
    .into_iter()
    .map(|effect| Track {
      notes: vec![Some(Slot::Note(test_note(Some(effect))))],
    })
    .collect();

    let timeline = Timeline::from_song(&state).unwrap();
    assert_eq!(timeline.rows[0][0].duration, Duration::from_millis(125));
    assert_eq!(
      timeline.notes,
      [
        (-123_750_000, 0),
        (-1_250_000, 1),
        (0, 2),
        (0, 3),
        (1_250_000, 4),
        (123_750_000, 5),
      ]
      .map(|(time, track_index)| NoteEvent {
        time,
        sequence_index: 0,
        row_index: 0,
        track_index,
      })
    );
  }

  #[test]
  fn timeline_schedules_each_occurrence_and_sorts_notes_across_rows() {
    let mut state = minimal_song();
    state.test_patterns_mut()[0].num_rows = std::num::NonZero::new(3).unwrap();
    state.test_patterns_mut()[0].rows_per_beat = NonZeroU8::new(16).unwrap();
    state.test_patterns_mut()[0].tracks.push(Track {
      notes: vec![
        Some(Slot::Note(test_note(None))),
        None,
        Some(Slot::Note(test_note(None))),
      ],
    });

    let mut long_pattern = state.patterns()[0].clone();
    long_pattern.title = "Long".to_owned();
    long_pattern.num_rows = std::num::NonZero::new(1).unwrap();
    long_pattern.rows_per_beat = NonZeroU8::new(1).unwrap();
    long_pattern.tracks[0].notes = vec![Some(Slot::Note(test_note(Some(Effect::Note(
      NoteEffect::Advance(TwoDigits::new(90).unwrap()),
    )))))];
    state.test_patterns_mut().push(long_pattern);
    state.test_sequence_mut().titles.push("Long".to_owned());
    state.test_sequence_mut().titles.push("Pattern".to_owned());
    state
      .test_sequence_mut()
      .titles
      .push("Missing pool pattern".to_owned());
    state.test_sequence_mut().end_of_song = 2;

    let timeline = Timeline::from_song(&state).unwrap();
    assert_eq!(
      timeline.rows[1][0].start_time,
      Duration::from_micros(93_750)
    );
    assert_eq!(timeline.rows[1][0].duration, Duration::from_millis(500));
    assert_eq!(
      timeline.rows[2][0].start_time,
      Duration::from_micros(593_750)
    );
    assert_eq!(
      timeline.notes,
      [
        (-356_250_000, 1, 0),
        (0, 0, 0),
        (62_500_000, 0, 2),
        (593_750_000, 2, 0),
        (656_250_000, 2, 2),
      ]
      .map(|(time, sequence_index, row_index)| NoteEvent {
        time,
        sequence_index,
        row_index,
        track_index: 0,
      })
    );
  }

  #[test]
  fn starts_with_program_changes_and_notes_in_track_order() {
    let state: AppState = serde_json::from_str(include_str!("../tests/test.json")).unwrap();
    let mut player_state = PlayerState {
      sequence_index: 1,
      ..Default::default()
    };
    let mut midi = RecordingMidiSink(Vec::new());

    Playback::start(
      &state,
      &mut player_state,
      &mut NoteOutput::default(),
      &mut midi,
      Instant::now(),
    )
    .unwrap();

    assert_eq!(
      midi.0,
      vec![
        vec![MIDI_PROGRAM_CHANGE, 2],
        vec![MIDI_NOTE_ON, 36, 25],
        vec![MIDI_PROGRAM_CHANGE, 4],
        vec![MIDI_NOTE_ON, 40, 102]
      ]
    );
  }

  #[test]
  fn plays_missing_notes_in_declared_rows_as_empty() {
    let mut serialized_state: serde_json::Value =
      serde_json::from_str(include_str!("../tests/test.json")).unwrap();
    serialized_state["patterns"][0]["tracks"][0]["notes"] = serde_json::json!([null]);
    let state: AppState = serde_json::from_value(serialized_state).unwrap();
    let mut player_state = PlayerState {
      row_index: 7,
      ..Default::default()
    };
    let mut midi = RecordingMidiSink(Vec::new());

    Playback::start(
      &state,
      &mut player_state,
      &mut NoteOutput::default(),
      &mut midi,
      Instant::now(),
    )
    .unwrap();

    assert!(midi.0.is_empty());
  }

  #[test]
  fn fails_to_start_when_a_song_pattern_is_missing() {
    let mut state: AppState = serde_json::from_str(include_str!("../tests/test.json")).unwrap();
    state.test_sequence_mut().titles[1] = "Missing pattern".to_owned();
    let mut player_state = PlayerState {
      sequence_index: 1,
      row_index: 7,
      ..Default::default()
    };
    let mut midi = RecordingMidiSink(Vec::new());

    assert!(matches!(
      Playback::start(
        &state,
        &mut player_state,
        &mut NoteOutput::default(),
        &mut midi,
        Instant::now()
      ),
      Err(error) if error.to_string() == "Pattern not found: Missing pattern"
    ));
  }

  #[test]
  fn player_starts_at_editor_position_or_song_start_from_pool() {
    let mut state = minimal_song();
    state.test_patterns_mut()[0].num_rows = std::num::NonZero::new(2).unwrap();
    state.test_patterns_mut()[0].tracks.push(Track {
      notes: vec![
        Some(pitched_note(0, 1, None)),
        Some(pitched_note(1, 1, None)),
      ],
    });
    let mut last_pattern = state.patterns()[0].clone();
    last_pattern.title = "Last".to_owned();
    last_pattern.tracks[0].notes[1] = Some(pitched_note(4, 2, None));
    state.test_patterns_mut().push(last_pattern);
    state.test_sequence_mut().titles.push("Last".to_owned());
    state.test_sequence_mut().titles.push("Pattern".to_owned());
    state.test_sequence_mut().end_of_song = 1;
    state.focus.row_index = 1;

    // The second row of each song pattern and the first row have distinct notes.
    // Reusing the player checks that each start replaces the previous position.
    let mut player = Player::default();
    for (focus_index, expected_position, instrument, pitch) in
      [(0, (0, 1), 1, 37), (1, (1, 1), 2, 40), (2, (0, 0), 1, 36)]
    {
      state.test_sequence_mut().focus_index = focus_index;
      let mut midi = RecordingMidiSink(Vec::new());
      let now = Instant::now();
      player.start(&state, &mut midi, now).unwrap();
      assert_eq!(
        (player.state().sequence_index, player.state().row_index),
        expected_position
      );
      assert_eq!(
        midi.0,
        vec![
          vec![MIDI_PROGRAM_CHANGE, instrument],
          vec![MIDI_NOTE_ON, pitch, 64]
        ]
      );
      // At the default 120 BPM and four rows per beat, a row lasts 125 ms.
      assert_eq!(
        player.next_deadline(),
        Some(now + Duration::from_millis(125))
      );
      player.stop();
    }
  }

  #[test]
  fn starting_an_active_player_preserves_position_and_schedule() {
    let mut state = minimal_song();
    state.test_patterns_mut()[0].num_rows = std::num::NonZero::new(2).unwrap();
    state.test_patterns_mut()[0].tracks.push(Track {
      notes: vec![Some(pitched_note(0, 1, Some(90)))],
    });
    let now = Instant::now();
    let mut player = Player::default();
    let mut midi = RecordingMidiSink(Vec::new());
    player.start(&state, &mut midi, now).unwrap();
    let deadline = player.next_deadline();
    state.focus.row_index = 1;

    // The first note is delayed, so it remains pending when the second start fails.
    assert!(player.start(&state, &mut midi, now).is_err());
    assert_eq!(
      (player.state().sequence_index, player.state().row_index),
      (0, 0)
    );
    assert_eq!(player.next_deadline(), deadline);
    assert!(midi.0.is_empty());
    player.tick(&state, &mut midi, deadline.unwrap()).unwrap();
    assert_eq!(
      midi.0,
      vec![vec![MIDI_PROGRAM_CHANGE, 1], vec![MIDI_NOTE_ON, 36, 64]]
    );
  }

  #[test]
  fn player_start_and_stop_manage_the_active_playback() {
    let state: AppState = serde_json::from_str(include_str!("../tests/test.json")).unwrap();
    let mut midi = RecordingMidiSink(Vec::new());
    let mut player = Player::default();

    assert!(player.next_deadline().is_none());
    player.start(&state, &mut midi, Instant::now()).unwrap();
    assert!(player.next_deadline().is_some());
    let messages_before_stop = midi.0.clone();
    player.stop();

    assert!(player.next_deadline().is_none());
    assert_eq!(midi.0, messages_before_stop);
    player.stop();
    assert!(player.next_deadline().is_none());
  }

  #[test]
  fn minimal_one_track_one_note_song_plays_loops_and_stops() {
    let mut state = minimal_song();
    state.test_patterns_mut()[0].tracks.push(Track {
      notes: vec![Some(Slot::Note(Note {
        octave: Octave(3),
        semitone: Semitone(4),
        instrument: InstrumentIndex(2),
        velocity: Velocity(80),
        effect: None,
      }))],
    });
    let now = Instant::now();
    let mut midi = RecordingMidiSink(Vec::new());
    let mut player = Player::default();

    player.start(&state, &mut midi, now).unwrap();

    assert_eq!(player.state().sequence_index, 0);
    assert_eq!(player.state().row_index, 0);
    assert_eq!(player.state().time, Duration::ZERO);
    assert_eq!(
      player.next_deadline(),
      Some(now + Duration::from_millis(125))
    );
    let initial_messages = midi.0.clone();

    player
      .tick(&state, &mut midi, now + Duration::from_millis(125))
      .unwrap();

    assert_eq!(player.state().sequence_index, 0);
    assert_eq!(player.state().row_index, 0);
    assert_eq!(initial_messages.len(), 2);
    assert_eq!(midi.0.len(), 3);
    assert_eq!(midi.0[2], initial_messages[1]);

    player.stop();
    assert!(player.next_deadline().is_none());
  }

  #[test]
  fn emits_a_program_change_and_note_on_without_a_note_off() {
    let mut midi = RecordingMidiSink(Vec::new());
    let mut player = Player::default();
    let note = Note {
      octave: Octave(3),
      semitone: Semitone(4),
      instrument: InstrumentIndex(2),
      velocity: Velocity(80),
      effect: None,
    };

    player
      .emit_note_on(minimal_song().instruments(), &note, &mut midi)
      .unwrap();

    assert_eq!(
      midi.0,
      vec![vec![MIDI_PROGRAM_CHANGE, 2], vec![MIDI_NOTE_ON, 40, 102]]
    );
  }

  #[test]
  fn selects_instrument_before_emitting_note_off() {
    let mut midi = RecordingMidiSink(Vec::new());
    let mut player = Player::default();
    let mut note = test_note(None);
    note.velocity = Velocity(0);

    player
      .emit_note_on(minimal_song().instruments(), &note, &mut midi)
      .unwrap();

    assert_eq!(
      midi.0,
      vec![vec![MIDI_PROGRAM_CHANGE, 0], vec![MIDI_NOTE_OFF, 36, 0]]
    );
  }

  fn custom_instruments() -> Instruments {
    serde_json::from_value(serde_json::json!({
      "CustomMapped": [
        {
          "name": "Split",
          "velocity_boundaries": [],
          "auto_stop_note": false,
          "mappings": [
            {"input_min": 36, "input_max": 36, "target_instrument": 5, "output_start": 60},
            {"input_min": 37, "input_max": 37, "target_instrument": 7, "output_start": 72}
          ]
        },
        {
          "name": "Shared program",
          "velocity_boundaries": [],
          "auto_stop_note": false,
          "mappings": [
            {"input_min": 36, "input_max": 36, "target_instrument": 7, "output_start": 80}
          ]
        }
      ]
    }))
    .unwrap()
  }

  fn auto_stop_instruments() -> Instruments {
    let mut json = serde_json::to_value(custom_instruments()).unwrap();
    json["CustomMapped"][0]["auto_stop_note"] = true.into();
    json["CustomMapped"][1]["auto_stop_note"] = true.into();
    serde_json::from_value(json).unwrap()
  }

  #[test]
  fn playback_checks_live_solos_for_delayed_looped_and_sought_notes() {
    let mut state = minimal_song();
    *state.test_instruments_mut() = custom_instruments();
    // Both instruments map to program 7, but audibility follows their source indices.
    state.test_patterns_mut()[0].tracks = vec![
      Track {
        notes: vec![Some(pitched_note(1, 0, None))],
      },
      Track {
        notes: vec![Some(pitched_note(0, 1, Some(40)))],
      },
    ];
    set_instrument_state(&mut state, 0, InstrumentState::Solo);
    let now = Instant::now();
    let mut midi = RecordingMidiSink(Vec::new());
    let mut player = Player::default();
    player.start(&state, &mut midi, now).unwrap();
    assert_eq!(
      midi.0,
      vec![vec![MIDI_PROGRAM_CHANGE, 7], vec![MIDI_NOTE_ON, 72, 64]]
    );

    // Switch solos before the 50 ms delayed note and the 125 ms loop boundary.
    set_instrument_state(&mut state, 0, InstrumentState::On);
    set_instrument_state(&mut state, 1, InstrumentState::Solo);
    player
      .tick(&state, &mut midi, now + Duration::from_millis(125))
      .unwrap();
    assert_eq!(midi.0.last(), Some(&vec![MIDI_NOTE_ON, 80, 64]));
    assert_eq!(midi.0.len(), 3);

    set_instrument_state(&mut state, 1, InstrumentState::On);
    set_instrument_state(&mut state, 0, InstrumentState::Solo);
    player
      .tick(&state, &mut midi, now + Duration::from_millis(250))
      .unwrap();
    assert_eq!(midi.0.last(), Some(&vec![MIDI_NOTE_ON, 72, 64]));
    assert_eq!(midi.0.len(), 4);

    // Seeking immediately revisits the muted first note, then the delayed note.
    set_instrument_state(&mut state, 0, InstrumentState::Mute);
    player
      .restart(&state, &mut midi, now + Duration::from_millis(260))
      .unwrap();
    assert_eq!(midi.0.len(), 4);
    player
      .tick(&state, &mut midi, now + Duration::from_millis(310))
      .unwrap();
    assert_eq!(midi.0.last(), Some(&vec![MIDI_NOTE_ON, 80, 64]));
    assert_eq!(midi.0.len(), 5);
  }

  #[test]
  fn muted_note_off_preserves_auto_stop_and_preview_remains_audible() {
    let mut state = minimal_song();
    *state.test_instruments_mut() = auto_stop_instruments();
    state.test_patterns_mut()[0].num_rows = std::num::NonZero::new(2).unwrap();
    let mut stop = test_note(None);
    stop.velocity = Velocity(0);
    state.test_patterns_mut()[0].tracks = vec![Track {
      notes: vec![Some(pitched_note(0, 0, None)), Some(Slot::Note(stop))],
    }];
    let now = Instant::now();
    let mut midi = RecordingMidiSink(Vec::new());
    let mut player = Player::default();
    player.start(&state, &mut midi, now).unwrap();
    set_instrument_state(&mut state, 0, InstrumentState::Mute);
    player
      .tick(&state, &mut midi, now + Duration::from_millis(125))
      .unwrap();
    assert_eq!(midi.0.len(), 2);

    // The suppressed note-off must not erase the previous auto-stop target.
    set_instrument_state(&mut state, 0, InstrumentState::On);
    player
      .tick(&state, &mut midi, now + Duration::from_millis(250))
      .unwrap();
    assert_eq!(
      &midi.0[2..],
      &[vec![MIDI_NOTE_OFF, 60, 0], vec![MIDI_NOTE_ON, 60, 64]]
    );
    set_instrument_state(&mut state, 0, InstrumentState::Mute);
    player
      .emit_note_on(state.instruments(), &test_note(None), &mut midi)
      .unwrap();
    assert_eq!(
      &midi.0[4..],
      &[
        vec![MIDI_NOTE_OFF, 60, 0],
        vec![MIDI_PROGRAM_CHANGE, 5],
        vec![MIDI_NOTE_ON, 60, 64],
      ]
    );
  }

  #[test]
  fn inaudible_notes_skip_mapping_but_keep_tempo_and_audible_errors() {
    let mut state = minimal_song();
    *state.test_instruments_mut() = custom_instruments();
    let mut note = test_note(Some(Effect::Song(SongEffect::SetTempo(
      TwoDigits::new(50).unwrap(),
    ))));
    note.semitone = Semitone(2);
    state.test_patterns_mut()[0].tracks = vec![Track {
      notes: vec![Some(Slot::Note(note))],
    }];
    set_instrument_state(&mut state, 0, InstrumentState::Mute);
    let now = Instant::now();
    let mut midi = RecordingMidiSink(Vec::new());
    let mut player = Player::default();
    player.start(&state, &mut midi, now).unwrap();
    assert!(midi.0.is_empty());
    assert!(player.take_mapping_warning().is_none());
    // Tempo 150 gives a 100 ms row even though its note is muted.
    assert_eq!(
      player.next_deadline(),
      Some(now + Duration::from_millis(100))
    );

    set_instrument_state(&mut state, 0, InstrumentState::On);
    player
      .tick(&state, &mut midi, now + Duration::from_millis(100))
      .unwrap();
    assert_mapping_warning(&mut player, "no mapping for pitch 38");
  }

  #[test]
  fn live_mute_suppresses_advanced_notes_without_losing_their_next_loop() {
    let mut state = minimal_song();
    *state.test_instruments_mut() = custom_instruments();
    state.test_patterns_mut()[0].num_rows = std::num::NonZero::new(2).unwrap();
    state.test_patterns_mut()[0].tracks = vec![Track {
      notes: vec![None, Some(pitched_note(0, 0, Some(-90)))],
    }];
    let now = Instant::now();
    let mut midi = RecordingMidiSink(Vec::new());
    let mut player = Player::default();
    player.start(&state, &mut midi, now).unwrap();
    set_instrument_state(&mut state, 0, InstrumentState::Mute);
    // A 90% advance places the second-row note 12.5 ms after playback starts.
    player
      .tick(&state, &mut midi, now + Duration::from_micros(12_500))
      .unwrap();
    assert!(midi.0.is_empty());
    set_instrument_state(&mut state, 0, InstrumentState::On);
    player
      .tick(&state, &mut midi, now + Duration::from_micros(262_500))
      .unwrap();
    assert_eq!(
      midi.0,
      vec![vec![MIDI_PROGRAM_CHANGE, 5], vec![MIDI_NOTE_ON, 60, 64]]
    );
  }

  #[test]
  fn solo_suppresses_unconfigured_notes_until_solo_is_cleared() {
    let mut state = minimal_song();
    *state.test_instruments_mut() = custom_instruments();
    state.test_patterns_mut()[0].tracks = vec![Track {
      notes: vec![Some(pitched_note(0, 2, None))],
    }];
    set_instrument_state(&mut state, 0, InstrumentState::Solo);
    let now = Instant::now();
    let mut player = Player::default();
    let mut midi = RecordingMidiSink(Vec::new());
    player.start(&state, &mut midi, now).unwrap();
    assert!(player.take_mapping_warning().is_none());
    set_instrument_state(&mut state, 0, InstrumentState::On);
    player
      .tick(&state, &mut midi, now + Duration::from_millis(125))
      .unwrap();
    assert_mapping_warning(&mut player, "not configured");
  }

  #[test]
  fn playback_propagates_midi_errors_after_unmuting() {
    struct FailingMidiSink;
    impl MidiSink for FailingMidiSink {
      fn send(&mut self, _: &[u8]) -> Result<()> {
        bail!("MIDI failure")
      }
    }

    let mut state = minimal_song();
    *state.test_instruments_mut() = custom_instruments();
    state.test_patterns_mut()[0].tracks = vec![Track {
      notes: vec![Some(pitched_note(0, 0, None))],
    }];
    set_instrument_state(&mut state, 0, InstrumentState::Mute);
    let now = Instant::now();
    let mut player = Player::default();
    player.start(&state, &mut FailingMidiSink, now).unwrap();
    set_instrument_state(&mut state, 0, InstrumentState::On);
    let error = player
      .tick(
        &state,
        &mut FailingMidiSink,
        now + Duration::from_millis(125),
      )
      .unwrap_err();
    assert!(error.to_string().contains("MIDI failure"));
  }

  #[test]
  fn disabled_auto_stop_allows_overlapping_preview_notes() {
    let instruments = custom_instruments();
    let mut midi = RecordingMidiSink(Vec::new());
    let mut player = Player::default();
    let mut note = test_note(None);

    player.emit_note_on(&instruments, &note, &mut midi).unwrap();
    note.semitone = Semitone(1);
    player.emit_note_on(&instruments, &note, &mut midi).unwrap();
    player.emit_note_on(&instruments, &note, &mut midi).unwrap();

    assert_eq!(
      midi.0,
      vec![
        vec![MIDI_PROGRAM_CHANGE, 5],
        vec![MIDI_NOTE_ON, 60, 64],
        vec![MIDI_PROGRAM_CHANGE, 7],
        vec![MIDI_NOTE_ON, 72, 64],
        vec![MIDI_PROGRAM_CHANGE, 7],
        vec![MIDI_NOTE_ON, 72, 64],
      ]
    );
  }

  #[test]
  fn auto_stop_preview_tracks_instruments_independently() {
    let instruments = auto_stop_instruments();
    let mut midi = RecordingMidiSink(Vec::new());
    let mut player = Player::default();
    let mut note = test_note(None);

    player.emit_note_on(&instruments, &note, &mut midi).unwrap();
    note.instrument = InstrumentIndex(1);
    player.emit_note_on(&instruments, &note, &mut midi).unwrap();
    note.instrument = InstrumentIndex(0);
    note.semitone = Semitone(1);
    player.emit_note_on(&instruments, &note, &mut midi).unwrap();
    assert_eq!(
      midi.0,
      vec![
        vec![MIDI_PROGRAM_CHANGE, 5],
        vec![MIDI_NOTE_ON, 60, 64],
        vec![MIDI_PROGRAM_CHANGE, 7],
        vec![MIDI_NOTE_ON, 80, 64],
        vec![MIDI_PROGRAM_CHANGE, 5],
        vec![MIDI_NOTE_OFF, 60, 0],
        vec![MIDI_PROGRAM_CHANGE, 7],
        vec![MIDI_NOTE_ON, 72, 64],
      ]
    );

    midi.0.clear();
    note.instrument = InstrumentIndex(1);
    note.semitone = Semitone(0);
    player.emit_note_on(&instruments, &note, &mut midi).unwrap();
    assert_eq!(
      midi.0,
      vec![
        vec![MIDI_NOTE_OFF, 80, 0],
        vec![MIDI_PROGRAM_CHANGE, 7],
        vec![MIDI_NOTE_ON, 80, 64],
      ]
    );
  }

  #[test]
  fn auto_stop_preview_only_clears_a_matching_explicit_note_off() {
    let instruments = auto_stop_instruments();
    let mut midi = RecordingMidiSink(Vec::new());
    let mut player = Player::default();
    let mut note = test_note(None);
    note.semitone = Semitone(1);
    player.emit_note_on(&instruments, &note, &mut midi).unwrap();

    // A note-off for a different pitch must not forget the sounding note.
    midi.0.clear();
    note.semitone = Semitone(0);
    note.velocity = Velocity(0);
    player.emit_note_on(&instruments, &note, &mut midi).unwrap();
    note.semitone = Semitone(1);
    note.velocity = Velocity(50);
    player.emit_note_on(&instruments, &note, &mut midi).unwrap();
    assert_eq!(
      midi.0,
      vec![
        vec![MIDI_PROGRAM_CHANGE, 5],
        vec![MIDI_NOTE_OFF, 60, 0],
        vec![MIDI_PROGRAM_CHANGE, 7],
        vec![MIDI_NOTE_OFF, 72, 0],
        vec![MIDI_PROGRAM_CHANGE, 7],
        vec![MIDI_NOTE_ON, 72, 64],
      ]
    );

    // A matching note-off prevents a redundant automatic note-off.
    midi.0.clear();
    note.velocity = Velocity(0);
    player.emit_note_on(&instruments, &note, &mut midi).unwrap();
    note.velocity = Velocity(50);
    player.emit_note_on(&instruments, &note, &mut midi).unwrap();
    assert_eq!(
      midi.0,
      vec![
        vec![MIDI_PROGRAM_CHANGE, 7],
        vec![MIDI_NOTE_OFF, 72, 0],
        vec![MIDI_PROGRAM_CHANGE, 7],
        vec![MIDI_NOTE_ON, 72, 64],
      ]
    );
  }

  #[test]
  fn auto_stop_playback_tracks_notes_across_seek_stop_and_preview() {
    let mut state = song_with_distinct_patterns();
    *state.test_instruments_mut() = auto_stop_instruments();
    state.test_sequence_mut().end_of_song = 1;
    state.test_patterns_mut()[0].tracks[0].notes[0] = Some(pitched_note(0, 0, None));
    state.test_patterns_mut()[1].tracks[0].notes[0] = Some(pitched_note(1, 0, None));
    let now = Instant::now();
    let mut midi = RecordingMidiSink(Vec::new());
    let mut player = Player::default();

    player.start(&state, &mut midi, now).unwrap();
    player.next_pattern(&state, &mut midi, now).unwrap();
    player.stop();
    let note = test_note(None);
    player
      .emit_note_on(state.instruments(), &note, &mut midi)
      .unwrap();
    player.start(&state, &mut midi, now).unwrap();
    assert_eq!(
      midi.0,
      vec![
        vec![MIDI_PROGRAM_CHANGE, 5],
        vec![MIDI_NOTE_ON, 60, 64],
        vec![MIDI_NOTE_OFF, 60, 0],
        vec![MIDI_PROGRAM_CHANGE, 7],
        vec![MIDI_NOTE_ON, 72, 64],
        vec![MIDI_NOTE_OFF, 72, 0],
        vec![MIDI_PROGRAM_CHANGE, 5],
        vec![MIDI_NOTE_ON, 60, 64],
        vec![MIDI_PROGRAM_CHANGE, 5],
        vec![MIDI_NOTE_OFF, 60, 0],
        vec![MIDI_NOTE_ON, 60, 64],
      ]
    );
  }

  #[test]
  fn auto_stop_on_loop_and_unmapped_notes_preserves_sounding_note() {
    let mut state = minimal_song();
    *state.test_instruments_mut() = auto_stop_instruments();
    state.test_patterns_mut()[0].tracks = vec![Track {
      notes: vec![Some(pitched_note(0, 0, None))],
    }];
    let now = Instant::now();
    let mut midi = RecordingMidiSink(Vec::new());
    let mut player = Player::default();
    player.start(&state, &mut midi, now).unwrap();
    let mut unmapped = test_note(None);
    unmapped.semitone = Semitone(2);
    player
      .emit_note_on(state.instruments(), &unmapped, &mut midi)
      .unwrap();
    assert_mapping_warning(&mut player, "no mapping for pitch 38");
    player
      .tick(&state, &mut midi, now + Duration::from_millis(125))
      .unwrap();
    assert_eq!(
      midi.0,
      vec![
        vec![MIDI_PROGRAM_CHANGE, 5],
        vec![MIDI_NOTE_ON, 60, 64],
        vec![MIDI_NOTE_OFF, 60, 0],
        vec![MIDI_NOTE_ON, 60, 64],
      ]
    );
  }

  #[test]
  fn preview_resolves_note_on_and_off_and_reports_missing_mappings() {
    let instruments = custom_instruments();
    let mut midi = RecordingMidiSink(Vec::new());
    let mut player = Player::default();
    let mut note = test_note(None);

    player.emit_note_on(&instruments, &note, &mut midi).unwrap();
    note.semitone = Semitone(1);
    note.velocity = Velocity(0);
    player.emit_note_on(&instruments, &note, &mut midi).unwrap();
    assert_eq!(
      midi.0,
      vec![
        vec![MIDI_PROGRAM_CHANGE, 5],
        vec![MIDI_NOTE_ON, 60, 64],
        vec![MIDI_PROGRAM_CHANGE, 7],
        vec![MIDI_NOTE_OFF, 72, 0],
      ]
    );

    note.semitone = Semitone(2);
    player.emit_note_on(&instruments, &note, &mut midi).unwrap();
    assert_mapping_warning(&mut player, "no mapping for pitch 38");
    note.instrument = InstrumentIndex(2);
    player.emit_note_on(&instruments, &note, &mut midi).unwrap();
    assert_mapping_warning(&mut player, "not configured");
    assert!(player.take_mapping_warning().is_none());
    assert_eq!(midi.0.len(), 4);
  }

  #[test]
  fn playback_resolves_pitches_and_caches_target_programs() {
    let mut state = minimal_song();
    *state.test_instruments_mut() = custom_instruments();
    let mut stop = test_note(None);
    stop.semitone = Semitone(1);
    stop.velocity = Velocity(0);
    // The first two notes share an editor instrument but select different programs.
    // The delayed note uses a different editor instrument but shares the last program.
    state.test_patterns_mut()[0].tracks = vec![
      Track {
        notes: vec![Some(pitched_note(0, 0, None))],
      },
      Track {
        notes: vec![Some(Slot::Note(stop))],
      },
      Track {
        notes: vec![Some(pitched_note(0, 1, Some(40)))],
      },
    ];
    let mut midi = RecordingMidiSink(Vec::new());
    let mut player = Player::default();
    let now = Instant::now();

    player.start(&state, &mut midi, now).unwrap();
    assert_eq!(
      midi.0,
      vec![
        vec![MIDI_PROGRAM_CHANGE, 5],
        vec![MIDI_NOTE_ON, 60, 64],
        vec![MIDI_PROGRAM_CHANGE, 7],
        vec![MIDI_NOTE_OFF, 72, 0],
      ]
    );
    // A 40% delay in a 125 ms row schedules the last note 50 ms later.
    assert_eq!(
      player.next_deadline(),
      Some(now + Duration::from_millis(50))
    );
    player
      .tick(&state, &mut midi, now + Duration::from_millis(50))
      .unwrap();
    assert_eq!(midi.0.last().unwrap(), &vec![MIDI_NOTE_ON, 80, 64]);
    assert_eq!(midi.0.len(), 5);
  }

  #[test]
  fn playback_skips_missing_mappings_at_start_and_scheduled_time_and_keeps_looping() {
    let mut state = minimal_song();
    *state.test_instruments_mut() = custom_instruments();
    state.test_patterns_mut()[0].tracks = vec![
      Track {
        notes: vec![Some(pitched_note(2, 0, None))],
      },
      Track {
        notes: vec![Some(pitched_note(0, 0, None))],
      },
      Track {
        notes: vec![Some(pitched_note(0, 2, Some(40)))],
      },
      Track {
        notes: vec![Some(pitched_note(1, 0, Some(40)))],
      },
    ];
    let mut midi = RecordingMidiSink(Vec::new());
    let mut player = Player::default();
    let now = Instant::now();
    player.start(&state, &mut midi, now).unwrap();
    assert_mapping_warning(&mut player, "no mapping for pitch 38");
    assert_eq!(
      midi.0,
      vec![vec![MIDI_PROGRAM_CHANGE, 5], vec![MIDI_NOTE_ON, 60, 64]]
    );
    // A 40% delay in the 125 ms row schedules both delayed notes at 50 ms.
    player
      .tick(&state, &mut midi, now + Duration::from_millis(50))
      .unwrap();
    assert_mapping_warning(&mut player, "not configured");
    assert_eq!(
      &midi.0[2..],
      &[vec![MIDI_PROGRAM_CHANGE, 7], vec![MIDI_NOTE_ON, 72, 64]]
    );
    // The next loop repeats the immediate notes at 125 ms and delayed notes at 175 ms.
    player
      .tick(&state, &mut midi, now + Duration::from_millis(175))
      .unwrap();
    assert_mapping_warning(&mut player, "not configured");
    assert_eq!(midi.0.len(), 8);
    assert_eq!(
      player.next_deadline(),
      Some(now + Duration::from_millis(250))
    );
  }

  #[test]
  fn playback_selects_instrument_for_note_off_and_caches_it() {
    let mut state = minimal_song();
    let mut stop = test_note(None);
    stop.instrument = InstrumentIndex(2);
    stop.semitone = Semitone(4);
    stop.velocity = Velocity(0);
    // The first stop changes instruments; the second reuses the selected program.
    state.test_patterns_mut()[0].tracks = vec![
      Track {
        notes: vec![Some(pitched_note(0, 1, None))],
      },
      Track {
        notes: vec![Some(Slot::Note(stop.clone()))],
      },
      Track {
        notes: vec![Some(Slot::Note(stop))],
      },
    ];
    let mut midi = RecordingMidiSink(Vec::new());
    let mut player = Player::default();

    player.start(&state, &mut midi, Instant::now()).unwrap();

    assert_eq!(
      midi.0,
      vec![
        vec![MIDI_PROGRAM_CHANGE, 1],
        vec![MIDI_NOTE_ON, 36, 64],
        vec![MIDI_PROGRAM_CHANGE, 2],
        vec![MIDI_NOTE_OFF, 40, 0],
        vec![MIDI_NOTE_OFF, 40, 0],
      ]
    );
  }

  #[test]
  fn linearizes_simultaneous_notes_with_program_changes() {
    let state: AppState = serde_json::from_str(include_str!("../tests/test.json")).unwrap();
    let mut player_state = PlayerState {
      sequence_index: 1,
      ..Default::default()
    };
    let now = Instant::now();
    let mut midi = RecordingMidiSink(Vec::new());
    let mut output = NoteOutput::default();
    let mut playback =
      Playback::start(&state, &mut player_state, &mut output, &mut midi, now).unwrap();

    assert_eq!(
      midi.0,
      vec![
        vec![MIDI_PROGRAM_CHANGE, 2],
        vec![MIDI_NOTE_ON, 36, 25],
        vec![MIDI_PROGRAM_CHANGE, 4],
        vec![MIDI_NOTE_ON, 40, 102]
      ]
    );

    let next_deadline = playback.next_deadline();
    playback
      .tick(
        &state,
        &mut player_state,
        &mut output,
        &mut midi,
        next_deadline,
      )
      .unwrap();
    assert_eq!(midi.0.len(), 4);
  }

  #[test]
  fn derives_row_time_and_schedule_from_left_to_right_tempo_effects() {
    let state: AppState = serde_json::from_str(include_str!("../tests/test.json")).unwrap();
    let now = Instant::now();
    let mut player_state = PlayerState {
      sequence_index: 1,
      row_index: 1,
      ..Default::default()
    };
    let mut midi = RecordingMidiSink(Vec::new());
    let mut output = NoteOutput::default();
    let mut playback =
      Playback::start(&state, &mut player_state, &mut output, &mut midi, now).unwrap();

    assert_eq!(player_state.time, Duration::from_millis(1_050));
    assert_eq!(playback.next_deadline(), now + Duration::from_millis(50));

    playback
      .tick(
        &state,
        &mut player_state,
        &mut output,
        &mut midi,
        now + Duration::from_millis(250),
      )
      .unwrap();

    assert_eq!(player_state.time, Duration::from_millis(1_300));
    assert_eq!(playback.next_deadline(), now + Duration::from_millis(300));
  }

  #[test]
  fn tempo_effect_boundaries_set_bpm_from_100_to_199() {
    let mut state = minimal_song();
    state.test_patterns_mut()[0].tracks.push(Track {
      notes: vec![Some(Slot::Note(test_note(None)))],
    });

    for (value, bpm) in [(0, 100), (99, 199)] {
      state.set_focused_note_effect(Some(Effect::Song(SongEffect::SetTempo(
        TwoDigits::new(value).unwrap(),
      ))));
      let timeline = Timeline::from_song(&state).unwrap();
      assert_eq!(
        timeline.rows[0][0].duration,
        row_duration(
          NonZeroU8::new(bpm).unwrap(),
          state.patterns()[0].rows_per_beat
        )
      );
    }
  }

  #[test]
  fn edited_tempo_is_used_for_row_timing_and_survives_serialization() {
    let mut state = crate::state::test_state();
    *state.test_initial_bpm_mut() = NonZeroU8::new(80).unwrap();
    state.set_focused_note_effect(Some(Effect::Song(SongEffect::SetTempo(
      TwoDigits::new(0).unwrap(),
    ))));
    let now = Instant::now();
    state.set_focused_note_effect_digit(2, now);
    state.set_focused_note_effect_digit(0, now);

    let json = serde_json::to_string(&state).unwrap();
    let loaded: AppState = serde_json::from_str(&json).unwrap();
    assert_eq!(
      loaded.get_current_pattern().get_note(0, 0).unwrap().effect,
      Some(Effect::Song(SongEffect::SetTempo(
        TwoDigits::new(20).unwrap()
      )))
    );
    let timeline = Timeline::from_song(&loaded).unwrap();
    assert_eq!(timeline.rows[0][0].duration, Duration::from_millis(125));

    state.focus.track_column = crate::state::pattern::TrackColumn::Effect;
    state.adjust_focused_note(true, true);
    let timeline = Timeline::from_song(&state).unwrap();
    assert_eq!(
      timeline.rows[0][0].duration,
      row_duration(
        NonZeroU8::new(121).unwrap(),
        state.patterns()[0].rows_per_beat
      )
    );
  }

  #[test]
  fn advances_to_the_next_pattern_with_its_tempo_and_resolution() {
    let state: AppState = serde_json::from_str(include_str!("../tests/test.json")).unwrap();
    let mut player_state = PlayerState {
      sequence_index: 1,
      row_index: 15,
      ..Default::default()
    };
    let now = Instant::now();
    let mut midi = RecordingMidiSink(Vec::new());
    let mut output = NoteOutput::default();
    let mut playback =
      Playback::start(&state, &mut player_state, &mut output, &mut midi, now).unwrap();

    assert_eq!(player_state.time, Duration::from_millis(1_750));
    playback
      .tick(
        &state,
        &mut player_state,
        &mut output,
        &mut midi,
        now + Duration::from_millis(50),
      )
      .unwrap();

    assert_eq!(player_state.sequence_index, 2);
    assert_eq!(player_state.row_index, 0);
    assert_eq!(player_state.time, Duration::from_millis(1_800));
    assert_eq!(playback.next_deadline(), now + Duration::from_millis(175));
    assert_eq!(
      midi.0,
      vec![vec![MIDI_PROGRAM_CHANGE, 2], vec![MIDI_NOTE_ON, 35, 115]]
    );
  }

  #[test]
  fn loops_after_the_last_song_pattern() {
    let mut state: AppState = serde_json::from_str(include_str!("../tests/test.json")).unwrap();
    state.test_sequence_mut().end_of_song = 0;
    let mut player_state = PlayerState {
      row_index: 7,
      ..Default::default()
    };
    let now = Instant::now();
    let mut midi = RecordingMidiSink(Vec::new());
    let mut output = NoteOutput::default();
    let mut playback =
      Playback::start(&state, &mut player_state, &mut output, &mut midi, now).unwrap();

    playback
      .tick(
        &state,
        &mut player_state,
        &mut output,
        &mut midi,
        now + Duration::from_millis(125),
      )
      .unwrap();

    assert_eq!(player_state.sequence_index, 0);
    assert_eq!(player_state.row_index, 0);
  }
}
