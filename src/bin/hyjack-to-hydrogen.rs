//! Convert a Hyjack song using the instruments and settings of a Hydrogen template.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;
use std::{env, fs};

use anyhow::{Context, Result, bail, ensure};
use hyjack::state::AppState;
use hyjack::state::instruments::Instruments;
use hyjack::state::pattern::{
  Effect, Note, NoteEffect, Pattern, Slot, SongEffect, midi_pitch_from_octave,
};
use hyjack::utils::fresh_name;
use roxmltree::{Document, Node};

const TICKS_PER_BEAT: f64 = 48.0;
const KEYS: [&str; 12] = [
  "C", "Cs", "D", "Ef", "E", "F", "Fs", "G", "Af", "A", "Bf", "B",
];

#[derive(Clone, PartialEq, Eq)]
struct RenderNote {
  position: usize,
  instrument: u32,
  velocity: u8,
  key: u8,
  octave: u8,
  auto_stop: bool,
}

struct Segment {
  base_name: String,
  start: f64,
  end: f64,
  bpm: u8,
  rows: usize,
  rows_per_beat: u8,
  tick_phase: f64,
  size: usize,
  notes: Vec<RenderNote>,
}

struct Event {
  time: f64,
  time_nanos: i128,
  instrument: u32,
  pitch: u8,
  velocity: u8,
  hyjack_instrument: u8,
  track: usize,
  auto_stop: bool,
  context: String,
}

struct RowTiming {
  time: f64,
  duration: f64,
  playback_time: Duration,
  playback_duration: Duration,
}

struct TemplateInstrument {
  id: u32,
  auto_stop: bool,
}

#[derive(Default)]
struct TickEvents {
  note_off: bool,
  auto_stop_off: bool,
  note_on: bool,
  auto_stop_on: bool,
  note_ons: usize,
}

fn child<'a, 'input>(node: Node<'a, 'input>, name: &str) -> Result<Node<'a, 'input>> {
  let mut matches = node
    .children()
    .filter(|child| child.is_element() && child.tag_name().name() == name);
  let found = matches
    .next()
    .with_context(|| format!("missing <{name}>"))?;
  ensure!(matches.next().is_none(), "multiple <{name}> elements");
  Ok(found)
}

fn template_instruments(song: Node<'_, '_>) -> Result<Vec<TemplateInstrument>> {
  let list = child(song, "instrumentList")?;
  let mut seen = HashSet::new();
  list
    .children()
    .filter(|node| node.is_element() && node.tag_name().name() == "instrument")
    .enumerate()
    .map(|(index, instrument)| {
      let id = child(instrument, "id")
        .with_context(|| format!("template instrument {index}"))?
        .text()
        .context("empty instrument ID")?
        .trim()
        .parse::<u32>()
        .with_context(|| format!("invalid ID for template instrument {index}"))?;
      ensure!(seen.insert(id), "duplicate template instrument ID {id}");
      let setting = instrument
        .children()
        .find(|node| node.is_element() && node.has_tag_name("isStopNote"));
      let text = setting.map(|node| {
        node
          .descendants()
          .filter(Node::is_text)
          .filter_map(|child| child.text())
          .collect::<String>()
      });
      // Hydrogen defaults missing or empty values to true; other values must equal "true".
      let auto_stop = text
        .as_deref()
        .is_none_or(|value| value.is_empty() || value == "true");
      Ok(TemplateInstrument { id, auto_stop })
    })
    .collect()
}

fn row_tempo(pattern: &Pattern, row: usize) -> Option<u8> {
  // When several tracks set the tempo on the same row, the last track wins.
  pattern
    .tracks
    .iter()
    .filter_map(|track| {
      match track
        .notes
        .get(row)
        .and_then(Option::as_ref)
        .and_then(Slot::effect)
      {
        Some(Effect::Song(SongEffect::SetTempo(value))) => Some(Effect::TEMPO_BASE + value.get()),
        _ => None,
      }
    })
    .next_back()
}

fn collect_row_events(
  pattern: &Pattern,
  row: usize,
  timing: &RowTiming,
  instruments: &Instruments,
  template_instruments: &[TemplateInstrument],
  events: &mut Vec<Event>,
) -> Result<()> {
  for (track_index, track) in pattern.tracks.iter().enumerate() {
    if let Some(note) = track
      .notes
      .get(row)
      .and_then(Option::as_ref)
      .and_then(Slot::note)
    {
      if !instruments.is_audible(note.instrument) {
        continue;
      }
      ensure!(
        note.octave.0 <= Note::MAX_OCTAVE
          && note.semitone.0 <= Note::MAX_SEMITONE
          && note.velocity.0 <= 99,
        "pattern {:?}, row {row}: invalid note",
        pattern.title
      );
      let pitch = midi_pitch_from_octave(note.octave, note.semitone);
      let (program, pitch) = instruments
        .resolve(note.instrument, pitch)
        .with_context(|| format!("pattern {:?}, row {row}", pattern.title))?;
      let instrument = template_instruments
        .get(program as usize)
        .with_context(|| {
          format!(
            "pattern {:?}, row {row}: no template instrument at index {program}",
            pattern.title
          )
        })?
        .id;
      let offset = match note.effect {
        Some(Effect::Note(NoteEffect::Delay(value))) => i128::from(value.get()),
        Some(Effect::Note(NoteEffect::Advance(value))) => -i128::from(value.get()),
        _ => 0,
      };
      let time_nanos = (timing.playback_time.as_nanos() as i128
        + timing.playback_duration.as_nanos() as i128 * offset / 100)
        .max(0);
      events.push(Event {
        time: (timing.time + timing.duration * offset as f64 / 100.0).max(0.0),
        time_nanos,
        instrument,
        pitch,
        velocity: note.midi_velocity(),
        hyjack_instrument: note.instrument.0,
        track: track_index,
        auto_stop: instruments.auto_stop_note(note.instrument),
        context: format!("pattern {:?}, row {row}", pattern.title),
      });
    }
  }
  Ok(())
}

fn finish_pattern_segments(segments: &mut [Segment], title: &str) -> Result<()> {
  let count = segments.len();
  let mut segment_start_row = 0;
  for (index, segment) in segments.iter_mut().enumerate() {
    if count > 1 {
      segment.base_name = format!("{title}#{index}");
    }
    let end_row = segment_start_row + segment.rows;
    let start_tick = segment_start_row as f64 * TICKS_PER_BEAT / f64::from(segment.rows_per_beat);
    let end_tick = end_row as f64 * TICKS_PER_BEAT / f64::from(segment.rows_per_beat);
    // Round absolute boundaries, not slice lengths, so slices retain the pattern's total size.
    segment.tick_phase = start_tick - start_tick.round();
    segment.size = (end_tick.round() - start_tick.round()) as usize;
    ensure!(
      segment.size > 0,
      "pattern {title:?}: a tempo slice is shorter than one Hydrogen tick"
    );
    segment_start_row = end_row;
  }
  Ok(())
}

fn place_events(
  segments: &mut [Segment],
  events: Vec<Event>,
  auto_stop_targets: &HashSet<u32>,
) -> Result<()> {
  for event in events {
    // Offsets can move notes across tempo slices or pattern boundaries.
    let mut index = segments.partition_point(|segment| segment.end <= event.time);
    if index == segments.len() {
      index -= 1;
    }
    let segment = &segments[index];
    // Compensate for floating-point error when a note falls on a half-tick.
    let mut position = ((event.time - segment.start) * f64::from(segment.bpm) * TICKS_PER_BEAT
      / 60.0
      + segment.tick_phase
      + 1e-9)
      .round()
      .max(0.0) as usize;
    if position >= segment.size {
      if index + 1 < segments.len() {
        index += 1;
        position = 0;
      } else {
        position = segment.size - 1;
      }
    }
    segments[index].notes.push(RenderNote {
      position,
      instrument: event.instrument,
      velocity: event.velocity,
      key: event.pitch % 12,
      octave: event.pitch / 12,
      auto_stop: event.auto_stop,
    });
  }
  for segment in segments {
    segment.notes.sort_by_key(|note| note.position);
    validate_tick_order(segment, auto_stop_targets)?;
  }
  Ok(())
}

fn validate_tick_order(segment: &Segment, auto_stop_targets: &HashSet<u32>) -> Result<()> {
  let mut simultaneous: HashMap<(usize, u32), TickEvents> = HashMap::new();
  for note in &segment.notes {
    let flags = simultaneous
      .entry((note.position, note.instrument))
      .or_default();
    if note.velocity == 0 {
      flags.note_off = true;
      flags.auto_stop_off |= note.auto_stop;
    } else {
      flags.note_on = true;
      flags.auto_stop_on |= note.auto_stop;
      flags.note_ons += 1;
    }
    // Hydrogen's song queue orders by time only, not by XML order.
    ensure!(
      !(flags.note_off && flags.note_on && (flags.auto_stop_off || flags.auto_stop_on)),
      "pattern {:?}, Hydrogen tick {}: auto-stop note-off and note-on for instrument {} \
       have an indeterminate playback order",
      segment.base_name,
      note.position,
      note.instrument
    );
    ensure!(
      flags.note_ons < 2 || !auto_stop_targets.contains(&note.instrument),
      "pattern {:?}, Hydrogen tick {}: simultaneous note-ons on auto-stop instrument {} \
       have an indeterminate playback order",
      segment.base_name,
      note.position,
      note.instrument
    );
  }
  Ok(())
}

fn validate_isolated_stop(
  active: &HashMap<u32, Vec<(u8, u8)>>,
  instrument: u32,
  note: (u8, u8),
  context: &str,
  action: &str,
) -> Result<()> {
  // Hydrogen releases every playing note on the target instrument, regardless of pitch.
  ensure!(
    active
      .get(&instrument)
      .is_none_or(|notes| notes.iter().all(|other| *other == note)),
    "{context}: Hydrogen {action} would also stop other notes on instrument {instrument}"
  );
  Ok(())
}

fn validate_hydrogen_auto_stop(
  event: &Event,
  previous: Option<(u32, u8)>,
  active: &HashMap<u32, Vec<(u8, u8)>>,
) -> Result<()> {
  // Hydrogen stops every note on the target, not just this Hyjack instrument's previous note.
  let expected =
    previous.filter(|(instrument, _)| event.auto_stop && *instrument == event.instrument);
  ensure!(
    active
      .get(&event.instrument)
      .is_none_or(|notes| notes.iter().all(|note| {
        expected.is_some_and(|(_, pitch)| *note == (event.hyjack_instrument, pitch))
      })),
    "{}: Hydrogen auto-stop on instrument {} would also stop other notes; use separate template instruments",
    event.context,
    event.instrument
  );
  Ok(())
}

fn add_auto_stops(mut events: Vec<Event>, auto_stop_targets: &HashSet<u32>) -> Result<Vec<Event>> {
  if !events.iter().any(|event| event.auto_stop) {
    return Ok(events);
  }
  // Playback dispatches equal-time events in track order.
  events.sort_by_key(|event| (event.time_nanos, event.track));
  let mut sounding = [None; 256];
  let mut active: HashMap<u32, Vec<(u8, u8)>> = HashMap::new();
  let mut result = Vec::new();
  for event in events {
    let index = usize::from(event.hyjack_instrument);
    if event.velocity != 0 && auto_stop_targets.contains(&event.instrument) {
      validate_hydrogen_auto_stop(&event, sounding[index], &active)?;
    }
    if event.auto_stop && event.velocity != 0 {
      if let Some((instrument, pitch)) = sounding[index] {
        validate_isolated_stop(
          &active,
          instrument,
          (event.hyjack_instrument, pitch),
          &event.context,
          "auto-stop",
        )?;
        if instrument == event.instrument {
          ensure!(
            auto_stop_targets.contains(&instrument),
            "{}: same-instrument retrigger requires Hydrogen auto-stop for template instrument {}; enable isStopNote",
            event.context,
            instrument
          );
        } else {
          result.push(Event {
            time: event.time,
            time_nanos: event.time_nanos,
            instrument,
            pitch,
            velocity: 0,
            hyjack_instrument: event.hyjack_instrument,
            track: event.track,
            auto_stop: true,
            context: event.context.clone(),
          });
        }
        if let Some(notes) = active.get_mut(&instrument) {
          notes.retain(|note| *note != (event.hyjack_instrument, pitch));
        }
      }
      sounding[index] = Some((event.instrument, event.pitch));
    } else if event.velocity == 0 {
      if event.auto_stop {
        validate_isolated_stop(
          &active,
          event.instrument,
          (event.hyjack_instrument, event.pitch),
          &event.context,
          "note-off",
        )?;
      }
      for (other_index, previous) in sounding.iter().enumerate() {
        if let Some((instrument, pitch)) = previous {
          ensure!(
            *instrument != event.instrument || (other_index == index && *pitch == event.pitch),
            "{}: Hydrogen note-off would also stop a different auto-stop note on instrument {}",
            event.context,
            event.instrument
          );
        }
      }
      if event.auto_stop && sounding[index] == Some((event.instrument, event.pitch)) {
        sounding[index] = None;
      }
      if let Some(notes) = active.get_mut(&event.instrument) {
        notes.retain(|note| note.1 != event.pitch);
      }
    }
    if event.velocity != 0 {
      active
        .entry(event.instrument)
        .or_default()
        .push((event.hyjack_instrument, event.pitch));
    }
    result.push(event);
  }
  Ok(result)
}

fn timeline(song: &AppState, instruments: &[TemplateInstrument]) -> Result<Vec<Segment>> {
  let mut patterns = HashMap::new();
  for pattern in song.patterns() {
    ensure!(
      patterns.insert(pattern.title.as_str(), pattern).is_none(),
      "duplicate pattern title {:?}",
      pattern.title
    );
  }

  let mut segments: Vec<Segment> = Vec::new();
  let mut events = Vec::new();
  let mut time = 0.0;
  let mut playback_time = Duration::ZERO;
  let mut bpm = song.initial_bpm().get();
  for title in song
    .sequence()
    .titles
    .iter()
    .take(song.sequence().end_of_song + 1)
  {
    let pattern = patterns
      .get(title.as_str())
      .with_context(|| format!("pattern not found: {title:?}"))?;
    let first_segment = segments.len();

    for row in 0..pattern.num_rows.get() {
      let tempo = row_tempo(pattern, row);
      if let Some(new_bpm) = tempo {
        bpm = new_bpm;
      }
      if row == 0 || tempo.is_some() {
        segments.push(Segment {
          base_name: title.clone(),
          start: time,
          end: time,
          bpm,
          rows: 0,
          rows_per_beat: pattern.rows_per_beat.get(),
          tick_phase: 0.0,
          size: 0,
          notes: Vec::new(),
        });
      }
      let playback_duration =
        Duration::from_secs(60).div_f64(f64::from(bpm) * f64::from(pattern.rows_per_beat.get()));
      let duration = 60.0 / (f64::from(bpm) * f64::from(pattern.rows_per_beat.get()));
      let timing = RowTiming {
        time,
        duration,
        playback_time,
        playback_duration,
      };
      collect_row_events(
        pattern,
        row,
        &timing,
        song.instruments(),
        instruments,
        &mut events,
      )?;
      time += duration;
      playback_time += playback_duration;
      let segment = segments.last_mut().expect("a row starts a segment");
      segment.rows += 1;
      segment.end = time;
    }

    finish_pattern_segments(&mut segments[first_segment..], title)?;
  }

  let auto_stop_targets: HashSet<_> = events
    .iter()
    .filter(|event| event.auto_stop)
    .map(|event| event.instrument)
    .filter(|id| {
      instruments
        .iter()
        .any(|instrument| instrument.id == *id && instrument.auto_stop)
    })
    .collect();
  place_events(
    &mut segments,
    add_auto_stops(events, &auto_stop_targets)?,
    &auto_stop_targets,
  )?;
  Ok(segments)
}

fn xml_text(value: &str) -> Result<String> {
  let mut escaped = String::new();
  for ch in value.chars() {
    match ch {
      '&' => escaped.push_str("&amp;"),
      '<' => escaped.push_str("&lt;"),
      '>' => escaped.push_str("&gt;"),
      '\t'
      | '\n'
      | '\r'
      | '\u{20}'..='\u{d7ff}'
      | '\u{e000}'..='\u{fffd}'
      | '\u{10000}'..='\u{10ffff}' => escaped.push(ch),
      _ => bail!("text contains an invalid XML character"),
    }
  }
  Ok(escaped)
}

fn write_pattern(patterns: &mut String, name: &str, segment: &Segment) -> Result<()> {
  writeln!(
    patterns,
    "<pattern><name>{}</name><info></info><category>not_categorized</category><size>{}</size><denominator>4</denominator><noteList>",
    xml_text(name)?,
    segment.size
  )?;
  for note in &segment.notes {
    writeln!(
      patterns,
      "<note><position>{}</position><leadlag>0</leadlag><velocity>{}</velocity><pan_L>1</pan_L><pan_R>1</pan_R><pitch>0</pitch><instrument>{}</instrument><key>{}{}</key><length>{}</length><note_off>{}</note_off><probability>1</probability></note>",
      note.position,
      f64::from(note.velocity) / 127.0,
      note.instrument,
      KEYS[note.key as usize],
      i16::from(note.octave) - 3,
      if note.velocity == 0 { 1 } else { -1 },
      note.velocity == 0
    )?;
  }
  patterns.push_str("</noteList></pattern>\n");
  Ok(())
}

fn convert(song: &AppState, template: &str) -> Result<String> {
  let document = Document::parse(template).context("invalid Hydrogen template XML")?;
  let root = document.root_element();
  ensure!(root.tag_name().name() == "song", "expected a <song> root");
  let instruments = template_instruments(root)?;
  let segments = timeline(song, &instruments)?;
  let mut patterns = String::from("<patternList>\n");
  let mut sequence = String::from("<patternSequence>\n");
  let mut timeline = String::from("<BPMTimeLine>");
  let mut names: Vec<String> = Vec::new();
  let mut rendered: Vec<(&str, usize, &[RenderNote], String)> = Vec::new();
  let mut current_bpm = song.initial_bpm().get();
  let mut has_markers = false;

  for (bar, segment) in segments.iter().enumerate() {
    let existing = rendered.iter().find(|(base, size, notes, _)| {
      *base == segment.base_name && *size == segment.size && *notes == segment.notes
    });
    let name = if let Some((_, _, _, name)) = existing {
      name.clone()
    } else {
      let name = if names.contains(&segment.base_name) {
        fresh_name(&segment.base_name, names.iter().map(String::as_str))
      } else {
        segment.base_name.clone()
      };
      write_pattern(&mut patterns, &name, segment)?;
      names.push(name.clone());
      rendered.push((
        &segment.base_name,
        segment.size,
        &segment.notes,
        name.clone(),
      ));
      name
    };
    writeln!(
      sequence,
      "<group><patternID>{}</patternID></group>",
      xml_text(&name)?
    )?;
    if segment.bpm != current_bpm {
      write!(
        timeline,
        "<newBPM><BAR>{bar}</BAR><BPM>{}</BPM></newBPM>",
        segment.bpm
      )?;
      current_bpm = segment.bpm;
      has_markers = true;
    }
  }
  patterns.push_str("</patternList>");
  sequence.push_str("</patternSequence>");
  timeline.push_str("</BPMTimeLine>");

  let replacements = [
    (
      "name",
      format!("<name>{}</name>", xml_text(song.song_title())?),
    ),
    ("bpm", format!("<bpm>{}</bpm>", song.initial_bpm())),
    ("patternList", patterns),
    ("patternSequence", sequence),
    ("BPMTimeLine", timeline),
    (
      "isTimelineActivated",
      format!("<isTimelineActivated>{has_markers}</isTimelineActivated>"),
    ),
  ];
  let mut edits = Vec::new();
  for (name, replacement) in replacements {
    let node = child(root, name).with_context(|| format!("template: {name}"))?;
    edits.push((node.range(), replacement));
  }
  for name in ["virtualPatternList", "timeLineTag"] {
    if let Some(node) = root
      .children()
      .find(|node| node.is_element() && node.tag_name().name() == name)
    {
      edits.push((node.range(), format!("<{name}/>")));
    }
    if let Some(node) = root
      .children()
      .find(|node| node.is_element() && node.tag_name().name() == "mode")
    {
      edits.push((node.range(), "<mode>song</mode>".to_owned()));
    }
  }
  edits.sort_by_key(|(range, _)| std::cmp::Reverse(range.start));
  let mut output = template.to_owned();
  for (range, replacement) in edits {
    output.replace_range(range, &replacement);
  }
  Document::parse(&output).context("generated invalid Hydrogen XML")?;
  Ok(output)
}

fn output_destination(path: &Path) -> Result<PathBuf> {
  // Replace a symlink's target rather than replacing the link itself.
  match fs::symlink_metadata(path) {
    Ok(metadata) if metadata.file_type().is_symlink() => {
      fs::canonicalize(path).with_context(|| format!("resolving {}", path.display()))
    }
    Ok(_) => Ok(path.to_path_buf()),
    Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(path.to_path_buf()),
    Err(error) => Err(error).with_context(|| format!("reading {}", path.display())),
  }
}

fn write_output(path: &Path, output: &str) -> Result<()> {
  let destination = output_destination(path)?;
  let permissions = match fs::metadata(&destination) {
    Ok(metadata) => Some(metadata.permissions()),
    Err(error) if error.kind() == io::ErrorKind::NotFound => None,
    Err(error) => {
      return Err(error).with_context(|| format!("reading {}", destination.display()));
    }
  };
  let directory = destination
    .parent()
    .filter(|parent| !parent.as_os_str().is_empty())
    .unwrap_or(Path::new("."));
  // A temporary file beside the destination can be renamed over it after writing succeeds.
  let mut builder = tempfile::Builder::new();
  builder.prefix(".hyjack-");
  #[cfg(unix)]
  if permissions.is_none() {
    use std::os::unix::fs::PermissionsExt;
    // Match normal file creation permissions, subject to the process umask.
    builder.permissions(fs::Permissions::from_mode(0o666));
  }
  let mut temporary = builder
    .tempfile_in(directory)
    .with_context(|| format!("creating temporary file in {}", directory.display()))?;
  temporary
    .write_all(output.as_bytes())
    .and_then(|()| writeln!(temporary))
    .with_context(|| format!("writing {}", path.display()))?;
  if let Some(permissions) = permissions {
    temporary
      .as_file()
      .set_permissions(permissions)
      .with_context(|| format!("setting permissions for {}", path.display()))?;
  }
  temporary
    .persist(&destination)
    .with_context(|| format!("replacing {}", path.display()))?;
  Ok(())
}

struct Arguments {
  input: PathBuf,
  template: PathBuf,
  output: PathBuf,
}

fn parse_args() -> Result<Arguments> {
  let mut args = env::args_os();
  let program = args.next().unwrap_or_else(|| "hyjack-to-hydrogen".into());
  let usage = || {
    format!(
      "usage: {} <hyjack-song.json> -t <template.h2song> -o <hydrogen-song.h2song>",
      program.to_string_lossy()
    )
  };
  let mut positional = Vec::new();
  let mut template_path = None;
  let mut output_path = None;
  let mut positional_only = false;
  while let Some(arg) = args.next() {
    if !positional_only && arg == "--" {
      positional_only = true;
      continue;
    }

    let destination = if positional_only {
      None
    } else {
      match arg.to_str() {
        Some("-t" | "--template") => Some(&mut template_path),
        Some("-o" | "--output") => Some(&mut output_path),
        _ => None,
      }
    };
    if let Some(destination) = destination {
      ensure!(destination.is_none(), "{}", usage());
      let path = args.next().context(usage())?;
      ensure!(!path.to_string_lossy().starts_with('-'), "{}", usage());
      *destination = Some(PathBuf::from(path));
    } else {
      ensure!(
        positional_only || !arg.to_string_lossy().starts_with('-'),
        "{}",
        usage()
      );
      positional.push(arg);
    }
  }
  ensure!(positional.len() == 1, "{}", usage());
  Ok(Arguments {
    input: PathBuf::from(&positional[0]),
    template: template_path.context(usage())?,
    output: output_path.context(usage())?,
  })
}

fn main() -> Result<()> {
  let args = parse_args()?;
  let song = AppState::load_from_file(&args.input)
    .with_context(|| format!("loading {}", args.input.display()))?;
  let template = fs::read_to_string(&args.template)
    .with_context(|| format!("reading {}", args.template.display()))?;
  let output = convert(&song, &template).context("converting song")?;
  write_output(&args.output, &output)?;
  Ok(())
}

#[cfg(test)]
mod tests {
  use std::num::{NonZero, NonZeroU8};
  use std::time::Instant;

  use hyjack::player::{MIDI_NOTE_ON, MIDI_PROGRAM_CHANGE, MidiSink, Player};
  use hyjack::state::instruments::{InstrumentIndex, Instruments};
  use hyjack::state::pattern::{Octave, Pattern, Semitone, Track, Velocity};
  use hyjack::state::sequence::Sequence;
  use hyjack::utils::TwoDigits;
  use nonempty::NonEmpty;

  use super::*;

  const TEMPLATE: &str = r#"<song>
    <name>Old</name><bpm>100</bpm><isTimelineActivated>true</isTimelineActivated>
    <instrumentList><instrument><id>42</id><name>A</name><isStopNote>false</isStopNote></instrument>
      <instrument><id>7</id><name>B</name><isStopNote>false</isStopNote></instrument></instrumentList>
    <patternList><pattern><name>Old</name></pattern></patternList>
    <virtualPatternList><pattern>old</pattern></virtualPatternList>
    <patternSequence><group><patternID>Old</patternID></group></patternSequence>
    <BPMTimeLine><newBPM><BAR>0</BAR><BPM>42</BPM></newBPM></BPMTimeLine>
    <timeLineTag><tag>old</tag></timeLineTag><volume>0.5</volume>
  </song>"#;

  fn note(instrument: u8, velocity: u8, effect: Option<Effect>) -> Option<Slot> {
    Some(Slot::Note(Note {
      octave: Octave(3),
      semitone: Semitone(1),
      instrument: InstrumentIndex(instrument),
      velocity: Velocity(velocity),
      effect,
    }))
  }

  fn effect(effect: Effect) -> Option<Slot> {
    Some(Slot::OnlyEffect(effect))
  }

  fn value(number: u8) -> TwoDigits {
    TwoDigits::new(number).unwrap()
  }

  struct SongFixture {
    state: AppState,
    patterns: NonEmpty<Pattern>,
    sequence: Sequence,
  }

  impl SongFixture {
    fn snapshot(&self) -> AppState {
      // Build an initial document snapshot rather than bypassing AppState's edit boundary.
      let mut snapshot = serde_json::to_value(&self.state).unwrap();
      snapshot["patterns"] = serde_json::to_value(&self.patterns).unwrap();
      snapshot["sequence"] = serde_json::to_value(&self.sequence).unwrap();
      serde_json::from_value(snapshot).unwrap()
    }
  }

  fn song() -> SongFixture {
    let state = AppState::new_stub(
      "Test & <song>".to_owned(),
      NonZeroU8::new(90).unwrap(),
      Instruments::DirectMapped(vec![]),
    );
    SongFixture {
      patterns: state.patterns().clone(),
      sequence: state.sequence().clone(),
      state,
    }
  }

  fn text<'a>(node: Node<'a, '_>, name: &str) -> &'a str {
    child(node, name).unwrap().text().unwrap()
  }

  fn exported_notes<'a>(root: Node<'a, '_>) -> Vec<(&'a str, &'a str)> {
    child(root, "patternList")
      .unwrap()
      .descendants()
      .filter(|node| node.has_tag_name("note"))
      .map(|node| (text(node, "instrument"), text(node, "note_off")))
      .collect()
  }

  fn assert_export_error(song: &serde_json::Value, template: &str, expected: &str) {
    let error = format!(
      "{:#}",
      convert(&serde_json::from_value(song.clone()).unwrap(), template).unwrap_err()
    );
    assert!(error.contains(expected), "{error}");
  }

  #[derive(Default)]
  struct RecordingMidi(Vec<Vec<u8>>);

  impl MidiSink for RecordingMidi {
    fn send(&mut self, message: &[u8]) -> Result<()> {
      self.0.push(message.to_vec());
      Ok(())
    }
  }

  fn played_template_ids(state: &AppState) -> Vec<&'static str> {
    let mut midi = RecordingMidi::default();
    Player::default()
      .start(state, &mut midi, Instant::now())
      .unwrap();
    let mut program = None;
    let mut played = Vec::new();
    for message in midi.0 {
      match message[0] {
        MIDI_PROGRAM_CHANGE => program = Some(message[1]),
        // The template maps program indices 0 and 1 to Hydrogen IDs 42 and 7.
        MIDI_NOTE_ON => played.push(match program.unwrap() {
          0 => "42",
          1 => "7",
          other => panic!("unexpected MIDI program {other}"),
        }),
        _ => {}
      }
    }
    played
  }

  #[test]
  fn export_filters_direct_instruments_but_retains_tempo_and_template() {
    let mut song = song();
    song.state = AppState::new_stub(
      "Filtered".to_owned(),
      NonZeroU8::new(90).unwrap(),
      serde_json::from_value(serde_json::json!({
        "DirectMapped": [
          {"name": "On", "state": "On", "velocity_boundaries": []},
          {"name": "Muted", "state": "Mute", "velocity_boundaries": []}
        ]
      }))
      .unwrap(),
    );
    song.patterns.head.num_rows = NonZero::new(2).unwrap();
    song.patterns.head.tracks = vec![
      Track {
        notes: vec![
          note(1, 99, Some(Effect::Song(SongEffect::SetTempo(value(20))))),
          note(1, 0, None),
        ],
      },
      Track {
        notes: vec![note(0, 99, None), note(0, 0, None)],
      },
    ];
    let output = convert(&song.snapshot(), TEMPLATE).unwrap();
    let doc = Document::parse(&output).unwrap();
    let root = doc.root_element();
    // Template indices 0 and 1 map to Hydrogen IDs 42 and 7.
    assert_eq!(exported_notes(root), [("42", "false"), ("42", "true")]);
    assert_eq!(
      child(root, "instrumentList")
        .unwrap()
        .children()
        .filter(Node::is_element)
        .count(),
      2
    );
    let marker = child(root, "BPMTimeLine")
      .unwrap()
      .children()
      .find(Node::is_element)
      .unwrap();
    assert_eq!((text(marker, "BAR"), text(marker, "BPM")), ("0", "120"));
    assert_eq!(
      child(root, "patternSequence")
        .unwrap()
        .children()
        .filter(Node::is_element)
        .count(),
      1
    );

    let mut solo = serde_json::to_value(song.snapshot()).unwrap();
    solo["instruments"]["DirectMapped"][1]["state"] = "Solo".into();
    let output = convert(&serde_json::from_value(solo).unwrap(), TEMPLATE).unwrap();
    let doc = Document::parse(&output).unwrap();
    assert_eq!(
      exported_notes(doc.root_element()),
      [("7", "false"), ("7", "true")]
    );
  }

  #[test]
  fn export_and_playback_agree_for_mute_and_multiple_solos() {
    for (first, second, expected) in [
      ("On", "On", vec!["42", "7"]),
      ("Solo", "Solo", vec!["42", "7"]),
      ("Solo", "On", vec!["42"]),
      ("Mute", "On", vec!["7"]),
      ("Mute", "Mute", vec![]),
    ] {
      let mut song = song();
      song.state = AppState::new_stub(
        "Parity".to_owned(),
        NonZeroU8::new(90).unwrap(),
        serde_json::from_value(serde_json::json!({
          "DirectMapped": [
            {"name": "First", "state": first, "velocity_boundaries": []},
            {"name": "Second", "state": second, "velocity_boundaries": []}
          ]
        }))
        .unwrap(),
      );
      song.patterns.head.num_rows = NonZero::new(1).unwrap();
      song.patterns.head.tracks = (0..2)
        .map(|index| Track {
          notes: vec![note(index, 99, None)],
        })
        .collect();
      let state = song.snapshot();
      let output = convert(&state, TEMPLATE).unwrap();
      let document = Document::parse(&output).unwrap();
      let exported: Vec<_> = exported_notes(document.root_element())
        .into_iter()
        .map(|(instrument, _)| instrument)
        .collect();
      assert_eq!(exported, expected, "{first}, {second}");
      assert_eq!(played_template_ids(&state), expected, "{first}, {second}");
    }
  }

  #[test]
  fn export_filters_custom_notes_before_resolution_and_conflict_checks() {
    let mut song = song();
    song.state = AppState::new_stub(
      "Filtered mappings".to_owned(),
      NonZeroU8::new(90).unwrap(),
      serde_json::from_value(serde_json::json!({
        "CustomMapped": [
          {"name": "First", "state": "Solo", "velocity_boundaries": [],
           "auto_stop_note": true, "mappings": [{"target_instrument": 0, "output_start": 0}]},
          {"name": "Second", "state": "On", "velocity_boundaries": [],
           "auto_stop_note": true, "mappings": [{"target_instrument": 0, "output_start": 0}]},
          {"name": "Bad mapping", "state": "Mute", "velocity_boundaries": [],
           "auto_stop_note": false, "mappings": [{"input_max": 35, "target_instrument": 1, "output_start": 0}]},
          {"name": "Bad target", "state": "Mute", "velocity_boundaries": [],
           "auto_stop_note": false, "mappings": [{"target_instrument": 127, "output_start": 0}]}
        ]
      }))
      .unwrap(),
    );
    song.patterns.head.tracks = (0..5)
      .map(|index| Track {
        notes: vec![note(index, 99, None)],
      })
      .collect();
    let snapshot = song.snapshot();
    let template = enable_first_template_auto_stop();
    let output = convert(&snapshot, &template).unwrap();
    let doc = Document::parse(&output).unwrap();
    assert_eq!(exported_notes(doc.root_element()), [("42", "false")]);

    let mut data = serde_json::to_value(snapshot).unwrap();
    // Without a solo, an unconfigured index must still reach mapping validation.
    data["instruments"]["CustomMapped"][0]["state"] = "On".into();
    assert_export_error(&data, &template, "custom instrument 4 is not configured");

    data["patterns"][0]["tracks"].as_array_mut().unwrap().pop();
    // The two audible instruments share an auto-stop target.
    assert_export_error(&data, &template, "would also stop other notes");

    data["instruments"]["CustomMapped"][1]["state"] = "Mute".into();
    for (index, expected) in [(2, "no mapping for pitch"), (3, "no template instrument")] {
      data["instruments"]["CustomMapped"][index]["state"] = "On".into();
      assert_export_error(&data, &template, expected);
      data["instruments"]["CustomMapped"][index]["state"] = "Mute".into();
    }
  }

  #[test]
  fn slices_repeated_patterns_and_places_advanced_notes_before_tempo_changes() {
    let mut song = song();
    song.patterns = NonEmpty::new(Pattern {
      title: "Pattern 1".to_owned(),
      num_rows: NonZero::new(4).unwrap(),
      rows_per_beat: NonZeroU8::new(4).unwrap(),
      tracks: vec![
        Track {
          notes: vec![
            note(0, 0, Some(Effect::Song(SongEffect::SetTempo(value(0))))),
            None,
            effect(Effect::Song(SongEffect::SetTempo(value(50)))),
            note(1, 99, Some(Effect::Note(NoteEffect::Delay(value(50))))),
          ],
        },
        Track {
          notes: vec![
            effect(Effect::Song(SongEffect::SetTempo(value(20)))),
            None,
            note(1, 50, Some(Effect::Note(NoteEffect::Advance(value(50))))),
          ],
        },
      ],
    });
    song.sequence.titles.push("Pattern 1".to_owned());
    song.sequence.end_of_song = 1;
    let output = convert(&song.snapshot(), TEMPLATE).unwrap();
    let document = Document::parse(&output).unwrap();
    let root = document.root_element();
    assert_eq!(text(root, "name"), "Test & <song>");
    assert_eq!(text(root, "bpm"), "90");
    assert_eq!(text(root, "isTimelineActivated"), "true");
    assert_eq!(text(root, "volume"), "0.5");
    assert_eq!(
      child(root, "virtualPatternList")
        .unwrap()
        .children()
        .count(),
      0
    );

    let groups: Vec<_> = child(root, "patternSequence")
      .unwrap()
      .children()
      .filter(Node::is_element)
      .map(|group| text(group, "patternID"))
      .collect();
    assert_eq!(
      groups,
      ["Pattern 1#0", "Pattern 1#1", "Pattern 1#0", "Pattern 1#1"]
    );

    let markers: Vec<_> = child(root, "BPMTimeLine")
      .unwrap()
      .children()
      .filter(Node::is_element)
      .map(|marker| (text(marker, "BAR"), text(marker, "BPM")))
      .collect();
    assert_eq!(
      markers,
      [("0", "120"), ("1", "150"), ("2", "120"), ("3", "150")]
    );

    let patterns: Vec<_> = child(root, "patternList")
      .unwrap()
      .children()
      .filter(Node::is_element)
      .collect();
    assert_eq!(patterns.len(), 2);
    assert_eq!(text(patterns[0], "size"), "24");
    assert_eq!(text(patterns[1], "size"), "24");
    let notes: Vec<_> = child(patterns[0], "noteList")
      .unwrap()
      .children()
      .filter(Node::is_element)
      .collect();
    assert_eq!(notes.len(), 2);
    assert_eq!(text(notes[0], "position"), "0");
    assert_eq!(text(notes[0], "instrument"), "42");
    assert_eq!(text(notes[0], "note_off"), "true");
    assert_eq!(text(notes[0], "key"), "Cs0");
    // The advance uses the new tempo's row duration, but lands in the previous slice.
    assert_eq!(text(notes[1], "position"), "19");
    assert_eq!(text(notes[1], "instrument"), "7");
    assert_eq!(
      text(notes[1], "velocity").parse::<f64>().unwrap(),
      64.0 / 127.0
    );
    let notes: Vec<_> = child(patterns[1], "noteList")
      .unwrap()
      .children()
      .filter(Node::is_element)
      .collect();
    assert_eq!(notes.len(), 1);
    assert_eq!(text(notes[0], "position"), "18");
  }

  #[test]
  fn advanced_notes_cross_pattern_boundaries_and_make_occurrence_specific_patterns() {
    let mut song = song();
    let first = &mut song.patterns.head;
    first.num_rows = NonZero::new(1).unwrap();
    first.rows_per_beat = NonZeroU8::new(4).unwrap();
    let mut second = first.clone();
    second.title = "Early".to_owned();
    second.tracks = vec![Track {
      notes: vec![note(
        0,
        99,
        Some(Effect::Note(NoteEffect::Advance(value(50)))),
      )],
    }];
    song.patterns.push(second);
    song.sequence.titles =
      NonEmpty::from_vec(vec!["Pattern 1".into(), "Early".into(), "Pattern 1".into()]).unwrap();
    song.sequence.end_of_song = 2;
    let output = convert(&song.snapshot(), TEMPLATE).unwrap();
    let doc = Document::parse(&output).unwrap();
    let root = doc.root_element();
    let groups: Vec<_> = child(root, "patternSequence")
      .unwrap()
      .children()
      .filter(Node::is_element)
      .map(|group| text(group, "patternID"))
      .collect();
    assert_eq!(groups, ["Pattern 1", "Early", "Pattern 1 copy"]);
    let patterns: Vec<_> = child(root, "patternList")
      .unwrap()
      .children()
      .filter(Node::is_element)
      .collect();
    let notes = child(patterns[0], "noteList").unwrap();
    assert_eq!(
      text(notes.children().find(Node::is_element).unwrap(), "position"),
      "6"
    );
    assert_eq!(text(root, "isTimelineActivated"), "false");
    assert_eq!(child(root, "BPMTimeLine").unwrap().children().count(), 0);
  }

  #[test]
  fn rejects_missing_instruments_and_unrepresentable_slices() {
    let mut song = song();
    song.patterns.head.tracks = vec![Track {
      notes: vec![note(2, 99, None)],
    }];
    assert!(format!("{:#}", convert(&song.snapshot(), TEMPLATE).unwrap_err()).contains("index 2"));
    song.patterns.head.tracks.clear();
    song.patterns.head.num_rows = NonZero::new(1).unwrap();
    song.patterns.head.rows_per_beat = NonZeroU8::new(255).unwrap();
    assert!(
      format!("{:#}", convert(&song.snapshot(), TEMPLATE).unwrap_err())
        .contains("shorter than one")
    );
    let duplicate = TEMPLATE.replace("<id>7</id>", "<id>42</id>");
    assert!(
      format!("{:#}", convert(&song.snapshot(), &duplicate).unwrap_err()).contains("duplicate")
    );
  }

  #[test]
  fn exports_custom_mappings_with_resolved_instruments_and_pitches() {
    let mut song = song();
    song.state = AppState::new_stub(
      "Mapped".to_owned(),
      NonZeroU8::new(90).unwrap(),
      serde_json::from_value(serde_json::json!({
        "CustomMapped": [
          {
            "name": "Kit",
            "velocity_boundaries": [],
            "auto_stop_note": false,
            "mappings": [
              { "input_max": 37, "target_instrument": 1, "output_start": 90 },
              { "input_min": 38, "target_instrument": 0, "output_start": 20 }
            ]
          },
          {
            "name": "Layered",
            "velocity_boundaries": [0.5],
            "auto_stop_note": false,
            "mappings": [{ "target_instrument": 1, "output_start": 0 }]
          }
        ]
      }))
      .unwrap(),
    );
    let mut second = note(0, 50, None).unwrap();
    let Slot::Note(second_note) = &mut second else {
      panic!("expected a note");
    };
    second_note.semitone = Semitone(2);
    song.patterns.head.tracks = vec![Track {
      notes: vec![note(0, 99, None), Some(second), note(1, 0, None)],
    }];
    let output = convert(&song.snapshot(), TEMPLATE).unwrap();
    let document = Document::parse(&output).unwrap();
    let notes: Vec<_> = child(document.root_element(), "patternList")
      .unwrap()
      .descendants()
      .filter(|node| node.has_tag_name("note"))
      .collect();
    assert_eq!(notes.len(), 3);
    // Template positions 0 and 1 have IDs 42 and 7, not matching their positions.
    // Pitches 37 and 38 straddle the mapping boundary and translate to 127 and 20.
    assert_eq!(
      (text(notes[0], "instrument"), text(notes[0], "key")),
      ("7", "G7")
    );
    assert_eq!(
      (text(notes[1], "instrument"), text(notes[1], "key")),
      ("42", "Af-2")
    );
    assert_eq!(
      (text(notes[2], "instrument"), text(notes[2], "key")),
      ("7", "Cs0")
    );
    assert_eq!(text(notes[2], "note_off"), "true");
  }

  fn auto_stop_song(enabled: bool) -> SongFixture {
    let mut song = song();
    song.state = AppState::new_stub(
      "Auto-stop".to_owned(),
      NonZeroU8::new(90).unwrap(),
      serde_json::from_value(serde_json::json!({
        "CustomMapped": [
          {
            "name": "Kit",
            "velocity_boundaries": [],
            "auto_stop_note": enabled,
            "mappings": [
              { "input_max": 37, "target_instrument": 0, "output_start": 0 },
              { "input_min": 38, "target_instrument": 1, "output_start": 38 }
            ]
          },
          {
            "name": "Other",
            "velocity_boundaries": [],
            "auto_stop_note": true,
            "mappings": [{ "target_instrument": 1, "output_start": 0 }]
          }
        ]
      }))
      .unwrap(),
    );
    song.patterns.head.num_rows = NonZero::new(2).unwrap();
    song
  }

  fn pitched_note(
    instrument: u8,
    semitone: u8,
    velocity: u8,
    effect: Option<Effect>,
  ) -> Option<Slot> {
    let mut slot = note(instrument, velocity, effect).unwrap();
    let Slot::Note(note) = &mut slot else {
      unreachable!();
    };
    note.semitone = Semitone(semitone);
    Some(slot)
  }

  fn enable_first_template_auto_stop() -> String {
    TEMPLATE.replacen(
      "<isStopNote>false</isStopNote>",
      "<isStopNote>true</isStopNote>",
      1,
    )
  }

  #[test]
  fn reads_hydrogen_auto_stop_settings_like_hydrogen() {
    for (setting, expected) in [
      ("", true),
      ("<isStopNote/>", true),
      ("<isStopNote>true</isStopNote>", true),
      ("<isStopNote>false</isStopNote>", false),
      ("<isStopNote> true </isStopNote>", false),
      ("<isStopNote>True</isStopNote>", false),
      ("<isStopNote>1</isStopNote>", false),
    ] {
      let xml = format!(
        "<song><instrumentList><instrument><id>1</id>{setting}</instrument></instrumentList></song>"
      );
      let doc = Document::parse(&xml).unwrap();
      assert_eq!(
        template_instruments(doc.root_element()).unwrap()[0].auto_stop,
        expected,
        "{setting}"
      );
    }
  }

  #[test]
  fn same_target_retriggers_use_template_auto_stop_across_repeated_patterns() {
    let mut song = auto_stop_song(true);
    song.patterns.head.tracks = vec![Track {
      notes: vec![pitched_note(0, 0, 99, None), pitched_note(0, 1, 99, None)],
    }];
    song.sequence.titles.push("Pattern 1".into());
    song.sequence.end_of_song = 1;
    let output = convert(&song.snapshot(), &enable_first_template_auto_stop()).unwrap();
    let doc = Document::parse(&output).unwrap();
    let patterns: Vec<_> = child(doc.root_element(), "patternList")
      .unwrap()
      .children()
      .filter(Node::is_element)
      .collect();
    assert_eq!(patterns.len(), 1);
    let notes: Vec<_> = patterns[0]
      .descendants()
      .filter(|node| node.has_tag_name("note"))
      .map(|note| {
        (
          text(note, "position"),
          text(note, "key"),
          text(note, "note_off"),
        )
      })
      .collect();
    assert_eq!(notes, [("0", "C0", "false"), ("12", "Cs0", "false")]);
    assert_eq!(
      child(doc.root_element(), "patternSequence")
        .unwrap()
        .children()
        .filter(Node::is_element)
        .count(),
      2
    );

    let error = format!("{:#}", convert(&song.snapshot(), TEMPLATE).unwrap_err());
    assert!(error.contains("enable isStopNote"), "{error}");
  }

  #[test]
  fn hydrogen_auto_stop_rejects_shared_sounding_notes() {
    let mut song = auto_stop_song(true);
    let mut instruments = serde_json::to_value(song.state.instruments()).unwrap();
    instruments["CustomMapped"][1]["auto_stop_note"] = false.into();
    instruments["CustomMapped"][1]["mappings"] = serde_json::json!([
      { "target_instrument": 0, "output_start": 0 }
    ]);
    song.state = AppState::new_stub(
      "Shared".into(),
      NonZeroU8::new(90).unwrap(),
      serde_json::from_value(instruments).unwrap(),
    );
    let template = enable_first_template_auto_stop();
    for (first, second) in [(0, 1), (1, 0)] {
      song.patterns.head.tracks = vec![Track {
        notes: vec![
          pitched_note(first, 1, 99, None),
          pitched_note(second, 1, 99, None),
        ],
      }];
      let error = format!("{:#}", convert(&song.snapshot(), &template).unwrap_err());
      assert!(error.contains("would also stop other notes"), "{error}");
    }
  }

  #[test]
  fn hydrogen_auto_stop_rejects_simultaneous_starts() {
    let mut song = auto_stop_song(true);
    song.patterns.head.tracks = vec![
      Track {
        notes: vec![pitched_note(0, 0, 99, None)],
      },
      Track {
        notes: vec![pitched_note(0, 1, 99, None)],
      },
    ];
    let error = format!(
      "{:#}",
      convert(&song.snapshot(), &enable_first_template_auto_stop()).unwrap_err()
    );
    assert!(error.contains("simultaneous note-ons"), "{error}");
  }

  #[test]
  fn explicit_note_off_before_same_target_note_does_not_require_auto_stop() {
    let mut song = auto_stop_song(true);
    song.patterns.head.num_rows = NonZero::new(3).unwrap();
    song.patterns.head.tracks = vec![Track {
      notes: vec![
        pitched_note(0, 1, 99, None),
        pitched_note(0, 1, 0, None),
        pitched_note(0, 0, 99, None),
      ],
    }];
    let output = convert(&song.snapshot(), TEMPLATE).unwrap();
    let doc = Document::parse(&output).unwrap();
    let notes: Vec<_> = doc
      .descendants()
      .filter(|node| node.has_tag_name("note"))
      .map(|note| text(note, "note_off"))
      .collect();
    assert_eq!(notes, ["false", "true", "false"]);
  }

  #[test]
  fn enabled_hydrogen_auto_stop_keeps_cross_target_note_offs() {
    let mut song = auto_stop_song(true);
    song.patterns.head.tracks = vec![Track {
      notes: vec![pitched_note(0, 1, 99, None), pitched_note(0, 2, 99, None)],
    }];
    let output = convert(&song.snapshot(), &enable_first_template_auto_stop()).unwrap();
    let doc = Document::parse(&output).unwrap();
    let notes: Vec<_> = doc
      .descendants()
      .filter(|node| node.has_tag_name("note"))
      .map(|note| (text(note, "instrument"), text(note, "note_off")))
      .collect();
    assert_eq!(notes, [("42", "false"), ("42", "true"), ("7", "false")]);
  }

  #[test]
  fn enabled_hydrogen_auto_stop_rejects_starts_quantized_to_the_same_tick() {
    let mut song = auto_stop_song(true);
    song.patterns.head.rows_per_beat = NonZeroU8::new(100).unwrap();
    song.patterns.head.tracks = vec![Track {
      notes: vec![pitched_note(0, 0, 99, None), pitched_note(0, 1, 99, None)],
    }];
    let template = enable_first_template_auto_stop();
    let error = format!("{:#}", convert(&song.snapshot(), &template).unwrap_err());
    assert!(error.contains("simultaneous note-ons"), "{error}");
  }

  #[test]
  fn enabled_hydrogen_auto_stop_rejects_simultaneous_explicit_off_and_on() {
    let mut song = auto_stop_song(true);
    song.patterns.head.tracks = vec![
      Track {
        notes: vec![pitched_note(0, 0, 99, None), pitched_note(0, 0, 0, None)],
      },
      Track {
        notes: vec![None, pitched_note(0, 1, 99, None)],
      },
    ];
    let error = format!(
      "{:#}",
      convert(&song.snapshot(), &enable_first_template_auto_stop()).unwrap_err()
    );
    assert!(error.contains("indeterminate playback order"), "{error}");
  }

  #[test]
  fn auto_stop_tracks_resolved_notes_across_repeated_patterns() {
    let mut song = auto_stop_song(true);
    song.patterns.head.tracks = vec![Track {
      notes: vec![pitched_note(0, 1, 99, None), pitched_note(0, 2, 99, None)],
    }];
    song.sequence.titles.push("Pattern 1".into());
    song.sequence.end_of_song = 1;
    let output = convert(&song.snapshot(), TEMPLATE).unwrap();
    let document = Document::parse(&output).unwrap();
    let root = document.root_element();
    let groups: Vec<_> = child(root, "patternSequence")
      .unwrap()
      .children()
      .filter(Node::is_element)
      .map(|group| text(group, "patternID"))
      .collect();
    assert_eq!(groups, ["Pattern 1", "Pattern 1 copy"]);
    let patterns: Vec<_> = child(root, "patternList")
      .unwrap()
      .children()
      .filter(Node::is_element)
      .collect();
    let notes: Vec<Vec<_>> = patterns
      .iter()
      .map(|pattern| {
        child(*pattern, "noteList")
          .unwrap()
          .children()
          .filter(Node::is_element)
          .map(|note| {
            (
              text(note, "position"),
              text(note, "instrument"),
              text(note, "key"),
              text(note, "note_off"),
            )
          })
          .collect()
      })
      .collect();
    assert_eq!(
      notes[0],
      [
        ("0", "42", "Cs0", "false"),
        ("12", "42", "Cs0", "true"),
        ("12", "7", "D0", "false")
      ]
    );
    assert_eq!(
      notes[1],
      [
        ("0", "7", "D0", "true"),
        ("0", "42", "Cs0", "false"),
        ("12", "42", "Cs0", "true"),
        ("12", "7", "D0", "false")
      ]
    );
  }

  #[test]
  fn auto_stop_obeys_event_time_and_explicit_note_offs() {
    let mut song = auto_stop_song(true);
    song.patterns.head.num_rows = NonZero::new(4).unwrap();
    song.patterns.head.tracks = vec![Track {
      notes: vec![
        pitched_note(0, 1, 99, Some(Effect::Note(NoteEffect::Delay(value(50))))),
        pitched_note(0, 1, 0, None),
        pitched_note(0, 2, 99, Some(Effect::Note(NoteEffect::Advance(value(50))))),
        pitched_note(0, 1, 99, None),
      ],
    }];
    let output = convert(&song.snapshot(), TEMPLATE).unwrap();
    let doc = Document::parse(&output).unwrap();
    let notes: Vec<_> = doc
      .descendants()
      .filter(|node| node.has_tag_name("note"))
      .map(|note| {
        (
          text(note, "position"),
          text(note, "instrument"),
          text(note, "note_off"),
        )
      })
      .collect();
    assert_eq!(
      notes,
      [
        ("6", "42", "false"),
        ("12", "42", "true"),
        ("18", "7", "false"),
        ("36", "7", "true"),
        ("36", "42", "false")
      ]
    );
  }

  #[test]
  fn disabled_and_independent_instruments_do_not_stop_each_other() {
    let mut song = auto_stop_song(false);
    song.patterns.head.tracks = vec![
      Track {
        notes: vec![pitched_note(0, 1, 99, None), pitched_note(0, 2, 99, None)],
      },
      Track {
        notes: vec![pitched_note(1, 1, 99, None), None],
      },
    ];
    let output = convert(&song.snapshot(), TEMPLATE).unwrap();
    let doc = Document::parse(&output).unwrap();
    let notes: Vec<_> = doc
      .descendants()
      .filter(|node| node.has_tag_name("note"))
      .collect();
    assert_eq!(notes.len(), 3);
    assert!(notes.iter().all(|note| text(*note, "note_off") == "false"));
  }

  #[test]
  fn auto_stop_tracks_two_instruments_and_ignores_a_nonmatching_note_off() {
    let mut song = auto_stop_song(true);
    let mut instruments = serde_json::to_value(song.state.instruments()).unwrap();
    instruments["CustomMapped"][1]["mappings"] = serde_json::json!([
      { "input_max": 37, "target_instrument": 2, "output_start": 0 },
      { "input_min": 38, "target_instrument": 3, "output_start": 38 }
    ]);
    song.state = AppState::new_stub(
      "Auto-stop".into(),
      NonZeroU8::new(90).unwrap(),
      serde_json::from_value(instruments).unwrap(),
    );
    song.patterns.head.num_rows = NonZero::new(3).unwrap();
    song.patterns.head.tracks = vec![
      Track {
        notes: vec![
          pitched_note(0, 1, 99, None),
          pitched_note(0, 2, 0, None),
          pitched_note(0, 2, 99, None),
        ],
      },
      Track {
        notes: vec![
          pitched_note(1, 1, 99, None),
          None,
          pitched_note(1, 2, 99, None),
        ],
      },
    ];
    let template = TEMPLATE.replace(
      "</instrumentList>",
      "<instrument><id>8</id></instrument><instrument><id>9</id></instrument></instrumentList>",
    );
    let output = convert(&song.snapshot(), &template).unwrap();
    let doc = Document::parse(&output).unwrap();
    let notes: Vec<_> = doc
      .descendants()
      .filter(|node| node.has_tag_name("note"))
      .map(|note| {
        (
          text(note, "position"),
          text(note, "instrument"),
          text(note, "note_off"),
        )
      })
      .collect();
    assert_eq!(
      notes,
      [
        ("0", "42", "false"),
        ("0", "8", "false"),
        ("12", "7", "true"),
        ("24", "42", "true"),
        ("24", "7", "false"),
        ("24", "8", "true"),
        ("24", "9", "false")
      ]
    );
  }

  #[test]
  fn auto_stop_follows_scheduled_time_across_pattern_and_tempo_boundaries() {
    let mut song = auto_stop_song(true);
    song.patterns.head.num_rows = NonZero::new(1).unwrap();
    song.patterns.head.tracks = vec![Track {
      notes: vec![pitched_note(0, 1, 99, None)],
    }];
    let mut second = song.patterns.head.clone();
    second.title = "Next".into();
    second.num_rows = NonZero::new(2).unwrap();
    second.tracks = vec![
      Track {
        notes: vec![
          pitched_note(0, 2, 99, Some(Effect::Note(NoteEffect::Advance(value(50))))),
          None,
        ],
      },
      Track {
        notes: vec![effect(Effect::Song(SongEffect::SetTempo(value(20)))), None],
      },
    ];
    song.patterns.push(second);
    song.sequence.titles.push("Next".into());
    song.sequence.end_of_song = 1;
    let output = convert(&song.snapshot(), TEMPLATE).unwrap();
    let doc = Document::parse(&output).unwrap();
    let notes: Vec<_> = doc
      .descendants()
      .filter(|node| node.has_tag_name("note"))
      .map(|note| {
        (
          text(note, "position"),
          text(note, "instrument"),
          text(note, "note_off"),
        )
      })
      .collect();
    assert_eq!(
      notes,
      [
        ("0", "42", "false"),
        ("8", "42", "true"),
        ("8", "7", "false")
      ]
    );
  }

  #[test]
  fn rejects_auto_stop_when_hydrogen_cannot_preserve_order_or_isolation() {
    let mut song = auto_stop_song(true);
    // Same-target retriggers require Hydrogen auto-stop.
    song.patterns.head.tracks = vec![Track {
      notes: vec![pitched_note(0, 1, 99, None), pitched_note(0, 1, 99, None)],
    }];
    assert!(
      format!("{:#}", convert(&song.snapshot(), TEMPLATE).unwrap_err())
        .contains("enable isStopNote")
    );

    // Distinct times may collapse to one Hydrogen tick.
    song.patterns.head.rows_per_beat = NonZeroU8::new(100).unwrap();
    song.patterns.head.tracks = vec![Track {
      notes: vec![pitched_note(0, 1, 99, None), pitched_note(0, 2, 99, None)],
    }];
    assert!(
      format!("{:#}", convert(&song.snapshot(), TEMPLATE).unwrap_err())
        .contains("indeterminate playback order")
    );
    song.patterns.head.rows_per_beat = NonZeroU8::new(4).unwrap();

    // Simultaneous notes on different targets still require an unrepresentable
    // stop of the first note in the same tick as its start.
    song.patterns.head.tracks = vec![
      Track {
        notes: vec![pitched_note(0, 1, 99, None)],
      },
      Track {
        notes: vec![pitched_note(0, 2, 99, None)],
      },
    ];
    assert!(
      format!("{:#}", convert(&song.snapshot(), TEMPLATE).unwrap_err())
        .contains("indeterminate playback order")
    );

    // A Hydrogen note-off releases every sounding note on its instrument.
    song.patterns.head.tracks = vec![
      Track {
        notes: vec![pitched_note(0, 2, 99, None), pitched_note(0, 1, 99, None)],
      },
      Track {
        notes: vec![pitched_note(1, 1, 99, None)],
      },
    ];
    assert!(
      format!("{:#}", convert(&song.snapshot(), TEMPLATE).unwrap_err())
        .contains("also stop other notes")
    );

    // A nonmatching pitch on the same target would also silence the tracked note.
    song.patterns.head.tracks = vec![Track {
      notes: vec![pitched_note(0, 0, 99, None), pitched_note(0, 1, 0, None)],
    }];
    assert!(
      format!("{:#}", convert(&song.snapshot(), TEMPLATE).unwrap_err())
        .contains("also stop other notes")
    );
  }

  #[test]
  fn fractional_tick_slices_preserve_the_pattern_total() {
    let mut song = song();
    song.patterns.head.num_rows = NonZero::new(7).unwrap();
    song.patterns.head.rows_per_beat = NonZeroU8::new(7).unwrap();
    song.patterns.head.tracks = vec![Track {
      notes: vec![effect(Effect::Song(SongEffect::SetTempo(value(20)))); 7],
    }];
    let output = convert(&song.snapshot(), TEMPLATE).unwrap();
    let document = Document::parse(&output).unwrap();
    let sizes: Vec<usize> = child(document.root_element(), "patternList")
      .unwrap()
      .children()
      .filter(Node::is_element)
      .map(|pattern| text(pattern, "size").parse().unwrap())
      .collect();
    // Seven rows at 48/7 ticks each must still add up to exactly 48 ticks.
    assert_eq!(sizes, [7, 7, 7, 6, 7, 7, 7]);
    assert_eq!(sizes.iter().sum::<usize>(), 48);
  }

  #[test]
  fn clamps_events_at_the_start_and_end_of_the_song() {
    let mut song = song();
    song.patterns.head.num_rows = NonZero::new(1).unwrap();
    song.patterns.head.tracks = vec![
      Track {
        notes: vec![note(
          0,
          99,
          Some(Effect::Note(NoteEffect::Advance(value(99)))),
        )],
      },
      Track {
        notes: vec![note(
          1,
          99,
          Some(Effect::Note(NoteEffect::Delay(value(99)))),
        )],
      },
    ];
    let output = convert(&song.snapshot(), TEMPLATE).unwrap();
    let document = Document::parse(&output).unwrap();
    let pattern = child(document.root_element(), "patternList")
      .unwrap()
      .children()
      .find(Node::is_element)
      .unwrap();
    let positions: Vec<_> = child(pattern, "noteList")
      .unwrap()
      .children()
      .filter(Node::is_element)
      .map(|note| text(note, "position"))
      .collect();
    assert_eq!(positions, ["0", "11"]);
  }
}
