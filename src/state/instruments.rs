use anyhow::{Result, bail, ensure};
use serde::{Deserialize, Serialize};

use crate::state::pattern::{Note, Velocity};
use crate::utils::{Adjustable, serialize_spaced_items};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct InstrumentIndex(pub u8);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct InstrumentName(pub String);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum InstrumentState {
  #[default]
  On,
  Mute,
  Solo,
}

impl InstrumentIndex {
  pub const MAX: u8 = 99;
  const LARGE_STEP: u8 = 8;
}

impl Adjustable for InstrumentIndex {
  /// Maximum allowed instrument index.
  type Context = InstrumentIndex;

  fn increase(&mut self, max_instrument: InstrumentIndex, small_step: bool) {
    let step = if small_step { 1 } else { Self::LARGE_STEP };

    // `max_instrument` should typically not exceed `MAX`, but we cap by `Self::MAX` to
    // ensure that we don't ever get more than two digits.
    self.0 = (self.0 + step).min(Self::MAX).min(max_instrument.0);
  }

  fn decrease(&mut self, _max_instrument: InstrumentIndex, small_step: bool) {
    let step = if small_step { 1 } else { Self::LARGE_STEP };
    self.0 = self.0.saturating_sub(step);
  }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstrumentMetadata {
  /// Used for display purposes only.
  pub name: InstrumentName,

  #[serde(default)]
  pub state: InstrumentState,

  /// Velocity boundaries for the instrument's layers. The boundaries must be in the range
  /// (0.0, 1.0) and in ascending order.
  ///
  /// Some instruments may have a rather coarse velocity resolution. For example, a snare
  /// drum may be recorded with five distinct velocity layers. Assuming these velocities
  /// are evenly distributed, the boundaries would be `[0.2, 0.4, 0.6, 0.8]`.
  ///
  /// An empty vector indicates that the instrument has full velocity resolution.
  pub velocity_boundaries: Vec<f64>,
}

#[derive(Clone, Serialize, Deserialize)]
pub enum Instruments {
  /// Instruments ordered according to their index. The same index is used both in the
  /// Hyjack editor and in the MIDI program mapping.
  DirectMapped(Vec<InstrumentMetadata>),
  /// Instruments whose input pitches map to MIDI programs and pitches.
  CustomMapped(Vec<CustomInstrument>),
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(try_from = "CustomInstrumentData")]
pub struct CustomInstrument {
  #[serde(flatten)]
  metadata: InstrumentMetadata,
  auto_stop_note: bool,
  #[serde(serialize_with = "serialize_spaced_items")]
  mappings: Vec<PitchMapping>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CustomInstrumentData {
  name: InstrumentName,
  #[serde(default)]
  state: InstrumentState,
  velocity_boundaries: Vec<f64>,
  auto_stop_note: bool,
  mappings: Vec<PitchMapping>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PitchMapping {
  #[serde(default, skip_serializing_if = "Option::is_none")]
  input_min: Option<u8>,
  #[serde(default, skip_serializing_if = "Option::is_none")]
  input_max: Option<u8>,
  target_instrument: u8,
  output_start: u8,
}

impl PitchMapping {
  const MAX_INPUT: u8 = Note::MAX_OCTAVE * 12 + Note::MAX_SEMITONE;
  const MAX_MIDI: u8 = 127;

  fn bounds(&self) -> (u8, u8) {
    (
      self.input_min.unwrap_or(0),
      self.input_max.unwrap_or(Self::MAX_INPUT),
    )
  }

  fn validate(&self, name: &str, index: usize) -> Result<()> {
    let (min, max) = self.bounds();
    ensure!(
      min <= Self::MAX_INPUT && max <= Self::MAX_INPUT,
      "custom instrument '{name}', mapping {index}: input bounds must be in 0..={}",
      Self::MAX_INPUT
    );
    ensure!(
      min <= max,
      "custom instrument '{name}', mapping {index}: input_min exceeds input_max"
    );
    ensure!(
      self.target_instrument <= Self::MAX_MIDI,
      "custom instrument '{name}', mapping {index}: target_instrument must be in 0..=127"
    );
    ensure!(
      u16::from(self.output_start) + u16::from(max - min) <= u16::from(Self::MAX_MIDI),
      "custom instrument '{name}', mapping {index}: translated output pitch exceeds 127"
    );
    Ok(())
  }
}

impl CustomInstrumentData {
  fn validate(&self) -> Result<()> {
    let name = &self.name.0;
    let boundaries = &self.velocity_boundaries;
    ensure!(
      boundaries
        .iter()
        .all(|&boundary| boundary > 0.0 && boundary < 1.0)
        && boundaries.windows(2).all(|pair| pair[0] < pair[1]),
      "custom instrument '{name}': velocity boundaries must be strictly increasing and between 0 and 1"
    );
    ensure!(
      boundaries.is_empty() || self.mappings.len() == 1,
      "custom instrument '{name}': velocity layers require exactly one mapping interval"
    );

    for (index, mapping) in self.mappings.iter().enumerate() {
      mapping.validate(name, index)?;
    }

    let mut ranges: Vec<_> = self.mappings.iter().map(PitchMapping::bounds).collect();
    ranges.sort_unstable();
    for pair in ranges.windows(2) {
      ensure!(
        u16::from(pair[1].0) == u16::from(pair[0].1) + 1,
        "custom instrument '{name}': mapping intervals overlap or have a gap"
      );
    }
    Ok(())
  }
}

impl TryFrom<CustomInstrumentData> for CustomInstrument {
  type Error = anyhow::Error;

  fn try_from(data: CustomInstrumentData) -> Result<Self> {
    data.validate()?;
    Ok(Self {
      metadata: InstrumentMetadata {
        name: data.name,
        state: data.state,
        velocity_boundaries: data.velocity_boundaries,
      },
      auto_stop_note: data.auto_stop_note,
      mappings: data.mappings,
    })
  }
}

impl InstrumentMetadata {
  /// Returns the midpoint velocity of a zero-based layer, using 0.0 and 1.0 as the outer
  /// boundaries. The midpoint is scaled to 0-100, rounded to the nearest integer, and
  /// clamped to the supported velocity range (0-99).
  ///
  /// `layer` must be at most `velocity_boundaries.len()`.
  fn layer_velocity(&self, layer: usize) -> Velocity {
    let lower = if layer == 0 {
      0.0
    } else {
      self.velocity_boundaries[layer - 1]
    };
    let upper = self.velocity_boundaries.get(layer).copied().unwrap_or(1.0);
    Velocity(
      ((lower + upper) * 50.0)
        .round()
        .clamp(0.0, f64::from(Velocity::MAX)) as u8,
    )
  }

  /// Returns the closest layer midpoint to `velocity`, choosing the lower midpoint when
  /// two are equally close.
  fn snap_velocity(&self, velocity: Velocity) -> Velocity {
    (0..=self.velocity_boundaries.len())
      .map(|layer| self.layer_velocity(layer))
      .min_by_key(|candidate| candidate.0.abs_diff(velocity.0))
      .expect("an instrument always has at least one layer")
  }

  fn adjust_velocity(&self, velocity: Velocity, increase: bool) -> Velocity {
    let mut midpoints =
      (0..=self.velocity_boundaries.len()).map(|layer| self.layer_velocity(layer));
    if increase {
      midpoints
        .find(|midpoint| midpoint.0 > velocity.0)
        .unwrap_or_else(|| self.layer_velocity(self.velocity_boundaries.len()))
    } else {
      midpoints
        .rev()
        .find(|midpoint| midpoint.0 < velocity.0)
        .unwrap_or_else(|| self.layer_velocity(0))
    }
  }
}

impl Instruments {
  pub fn get(&self, index: InstrumentIndex) -> Option<&InstrumentMetadata> {
    match self {
      Instruments::DirectMapped(instruments) => instruments.get(index.0 as usize),
      Instruments::CustomMapped(instruments) => instruments
        .get(index.0 as usize)
        .map(|instrument| &instrument.metadata),
    }
  }

  pub fn get_mut(&mut self, index: InstrumentIndex) -> Option<&mut InstrumentMetadata> {
    match self {
      Instruments::DirectMapped(instruments) => instruments.get_mut(index.0 as usize),
      Instruments::CustomMapped(instruments) => instruments
        .get_mut(index.0 as usize)
        .map(|instrument| &mut instrument.metadata),
    }
  }

  /// Solos take precedence over on instruments; muted instruments are never audible.
  /// Unconfigured indices remain audible without a solo so resolution can handle them.
  pub fn is_audible(&self, index: InstrumentIndex) -> bool {
    let has_solo = match self {
      Self::DirectMapped(instruments) => instruments
        .iter()
        .any(|instrument| instrument.state == InstrumentState::Solo),
      Self::CustomMapped(instruments) => instruments
        .iter()
        .any(|instrument| instrument.metadata.state == InstrumentState::Solo),
    };
    match self.get(index).map(|instrument| instrument.state) {
      Some(InstrumentState::Solo) => true,
      Some(InstrumentState::Mute) => false,
      Some(InstrumentState::On) | None => !has_solo,
    }
  }

  /// Resolve an editor instrument and input MIDI pitch to a MIDI program and output pitch.
  pub fn resolve(&self, index: InstrumentIndex, pitch: u8) -> Result<(u8, u8)> {
    match self {
      Self::DirectMapped(_) => Ok((index.0, pitch)),
      Self::CustomMapped(instruments) => {
        let Some(instrument) = instruments.get(index.0 as usize) else {
          bail!("custom instrument {} is not configured", index.0);
        };
        for mapping in &instrument.mappings {
          let (min, max) = mapping.bounds();
          if (min..=max).contains(&pitch) {
            return Ok((
              mapping.target_instrument,
              mapping.output_start + (pitch - min),
            ));
          }
        }
        bail!(
          "custom instrument {} '{}' has no mapping for pitch {pitch}",
          index.0,
          instrument.metadata.name.0
        )
      }
    }
  }

  pub fn get_name(&self, index: InstrumentIndex) -> Option<InstrumentName> {
    self.get(index).map(|instrument| instrument.name.clone())
  }

  pub fn auto_stop_note(&self, index: InstrumentIndex) -> bool {
    match self {
      Self::DirectMapped(_) => false,
      Self::CustomMapped(instruments) => instruments
        .get(index.0 as usize)
        .is_some_and(|instrument| instrument.auto_stop_note),
    }
  }

  pub fn snap_velocity(&self, index: InstrumentIndex, velocity: Velocity) -> Velocity {
    match self.get(index) {
      Some(instrument) if !instrument.velocity_boundaries.is_empty() => {
        instrument.snap_velocity(velocity)
      }
      _ => velocity,
    }
  }

  pub fn adjust_velocity(
    &self,
    index: InstrumentIndex,
    velocity: &mut Velocity,
    increase: bool,
    small_step: bool,
  ) {
    match self.get(index) {
      Some(instrument) if !instrument.velocity_boundaries.is_empty() => {
        *velocity = instrument.adjust_velocity(*velocity, increase);
      }
      _ => velocity.adjust((), increase, small_step),
    }
  }

  pub fn max_index(&self) -> Option<InstrumentIndex> {
    let len = match self {
      Instruments::DirectMapped(instruments) => instruments.len(),
      Instruments::CustomMapped(instruments) => instruments.len(),
    };
    len
      .checked_sub(1)
      .map(|index| InstrumentIndex(index.min(u8::MAX as usize) as u8))
  }
}

#[cfg(test)]
mod tests {
  use serde_json::{Value, json};

  use super::*;

  fn custom_instruments() -> Value {
    json!({
      "CustomMapped": [
        {
          "name": "Kit",
          "velocity_boundaries": [],
          "auto_stop_note": false,
          "mappings": [
            { "input_min": 36, "input_max": 71, "target_instrument": 1, "output_start": 36 },
            { "input_min": 12, "input_max": 35, "target_instrument": 0, "output_start": 104 }
          ]
        },
        {
          "name": "Layered",
          "velocity_boundaries": [0.2, 0.4, 0.8],
          "auto_stop_note": true,
          "mappings": [{ "target_instrument": 2, "output_start": 0 }]
        },
        { "name": "Empty", "velocity_boundaries": [], "auto_stop_note": false, "mappings": [] }
      ]
    })
  }

  #[test]
  fn custom_mappings_resolve_and_round_trip() {
    let mut json = custom_instruments();
    let instruments: Instruments = serde_json::from_value(json.clone()).unwrap();
    for instrument in json["CustomMapped"].as_array_mut().unwrap() {
      instrument["state"] = json!("On");
    }
    assert_eq!(serde_json::to_value(&instruments).unwrap(), json);
    for (index, pitch, expected) in [
      (0, 12, (0, 104)),
      (0, 35, (0, 127)),
      (0, 36, (1, 36)),
      (0, 71, (1, 71)),
      (1, 0, (2, 0)),
      (1, 107, (2, 107)),
    ] {
      assert_eq!(
        instruments.resolve(InstrumentIndex(index), pitch).unwrap(),
        expected
      );
    }
    for (index, pitch) in [(0, 11), (0, 72), (1, 108), (2, 0), (3, 0)] {
      assert!(instruments.resolve(InstrumentIndex(index), pitch).is_err());
    }
  }

  #[test]
  fn custom_auto_stop_must_be_present_and_boolean() {
    let mut json = custom_instruments();
    json["CustomMapped"][0]
      .as_object_mut()
      .unwrap()
      .remove("auto_stop_note");
    let error = serde_json::from_value::<Instruments>(json.clone())
      .err()
      .unwrap();
    assert!(error.to_string().contains("auto_stop_note"));
    let error = serde_json::from_str::<Instruments>(&json.to_string())
      .err()
      .unwrap();
    assert!(error.to_string().contains("auto_stop_note"));

    for invalid in [json!(null), json!("false"), json!(0)] {
      json["CustomMapped"][0]["auto_stop_note"] = invalid;
      assert!(serde_json::from_value::<Instruments>(json.clone()).is_err());
    }
  }

  #[test]
  fn instrument_objects_reject_unknown_fields() {
    let mut direct = json!({
      "DirectMapped": [{
        "name": "Direct",
        "velocity_boundaries": [],
        "mappings": []
      }]
    });
    let mut custom = custom_instruments();
    custom["CustomMapped"][0]["unexpected"] = json!(true);
    let mut mapping = custom_instruments();
    mapping["CustomMapped"][0]["mappings"][0]["unexpected"] = json!(true);

    for (invalid, field) in [
      (&direct, "mappings"),
      (&custom, "unexpected"),
      (&mapping, "unexpected"),
    ] {
      let error = serde_json::from_value::<Instruments>(invalid.clone())
        .err()
        .unwrap();
      assert!(error.to_string().contains(field), "{error}");
      let error = serde_json::from_str::<Instruments>(&invalid.to_string())
        .err()
        .unwrap();
      assert!(error.to_string().contains(field), "{error}");
    }

    direct["DirectMapped"][0]
      .as_object_mut()
      .unwrap()
      .remove("mappings");
    let instruments: Instruments = serde_json::from_value(direct.clone()).unwrap();
    direct["DirectMapped"][0]["state"] = json!("On");
    assert_eq!(serde_json::to_value(instruments).unwrap(), direct);
  }

  #[test]
  fn instrument_states_round_trip_and_reject_invalid_values() {
    let direct = json!({
      "DirectMapped": [
        { "name": "A", "velocity_boundaries": [] },
        { "name": "B", "velocity_boundaries": [], "state": "Mute" },
        { "name": "C", "velocity_boundaries": [], "state": "Solo" }
      ]
    });
    let mut custom = custom_instruments();
    custom["CustomMapped"][1]["state"] = json!("Mute");
    custom["CustomMapped"][2]["state"] = json!("Solo");
    for (variant, source) in [("DirectMapped", direct), ("CustomMapped", custom)] {
      let instruments: Instruments = serde_json::from_value(source.clone()).unwrap();
      for (index, expected) in [
        InstrumentState::On,
        InstrumentState::Mute,
        InstrumentState::Solo,
      ]
      .into_iter()
      .enumerate()
      {
        assert_eq!(
          instruments.get(InstrumentIndex(index as u8)).unwrap().state,
          expected
        );
      }
      let serialized = serde_json::to_value(&instruments).unwrap();
      assert_eq!(serialized[variant][0]["state"], json!("On"));
      let round_trip: Instruments = serde_json::from_str(&serialized.to_string()).unwrap();
      assert_eq!(serde_json::to_value(round_trip).unwrap(), serialized);

      for invalid in [
        json!("on"),
        json!("Other"),
        json!(null),
        json!(false),
        json!(1),
      ] {
        let mut invalid_source = source.clone();
        invalid_source[variant][0]["state"] = invalid;
        assert!(serde_json::from_value::<Instruments>(invalid_source.clone()).is_err());
        assert!(serde_json::from_str::<Instruments>(&invalid_source.to_string()).is_err());
      }
    }
  }

  #[test]
  fn audibility_uses_instrument_index_and_all_solos() {
    let mut custom = custom_instruments();
    custom["CustomMapped"][1]["mappings"][0]["target_instrument"] = json!(1);
    let custom: Instruments = serde_json::from_value(custom).unwrap();
    assert_eq!(
      custom.resolve(InstrumentIndex(0), 36).unwrap(),
      custom.resolve(InstrumentIndex(1), 36).unwrap()
    );
    for mut instruments in [
      Instruments::DirectMapped(vec![
        InstrumentMetadata {
          name: InstrumentName("A".to_owned()),
          state: InstrumentState::On,
          velocity_boundaries: vec![],
        };
        3
      ]),
      custom,
    ] {
      for index in 0..=u8::MAX {
        assert!(instruments.is_audible(InstrumentIndex(index)));
      }
      instruments.get_mut(InstrumentIndex(1)).unwrap().state = InstrumentState::Mute;
      assert!(!instruments.is_audible(InstrumentIndex(1)));
      assert!(instruments.is_audible(InstrumentIndex(0)));
      instruments.get_mut(InstrumentIndex(0)).unwrap().state = InstrumentState::Solo;
      instruments.get_mut(InstrumentIndex(2)).unwrap().state = InstrumentState::Solo;
      assert!(instruments.is_audible(InstrumentIndex(0)));
      assert!(!instruments.is_audible(InstrumentIndex(1)));
      assert!(instruments.is_audible(InstrumentIndex(2)));
      assert!(!instruments.is_audible(InstrumentIndex(u8::MAX)));
      instruments.get_mut(InstrumentIndex(0)).unwrap().state = InstrumentState::On;
      assert!(!instruments.is_audible(InstrumentIndex(0)));
      instruments.get_mut(InstrumentIndex(2)).unwrap().state = InstrumentState::On;
      assert!(instruments.is_audible(InstrumentIndex(0)));
      assert!(instruments.is_audible(InstrumentIndex(u8::MAX)));
      assert!(instruments.get_mut(InstrumentIndex(u8::MAX)).is_none());
    }
  }

  #[test]
  fn audibility_handles_empty_and_large_instrument_lists() {
    let empty: Instruments = serde_json::from_value(json!({ "CustomMapped": [] })).unwrap();
    assert!(empty.is_audible(InstrumentIndex(u8::MAX)));
    assert!(empty.resolve(InstrumentIndex(u8::MAX), 0).is_err());

    let mut instruments = Instruments::DirectMapped(vec![
      InstrumentMetadata {
        name: InstrumentName("Instrument".to_owned()),
        state: InstrumentState::On,
        velocity_boundaries: vec![],
      };
      257
    ]);
    instruments.get_mut(InstrumentIndex(u8::MAX)).unwrap().state = InstrumentState::Solo;
    assert!(instruments.is_audible(InstrumentIndex(u8::MAX)));
    assert!(!instruments.is_audible(InstrumentIndex(0)));
    instruments.get_mut(InstrumentIndex(u8::MAX)).unwrap().state = InstrumentState::On;
    // Even a solo beyond the representable index range must not wrap to index zero.
    if let Instruments::DirectMapped(entries) = &mut instruments {
      entries[256].state = InstrumentState::Solo;
    }
    assert!(!instruments.is_audible(InstrumentIndex(0)));
    assert!(!instruments.is_audible(InstrumentIndex(u8::MAX)));
  }

  #[test]
  fn custom_instruments_share_metadata_and_velocity_behavior() {
    let instruments: Instruments = serde_json::from_value(custom_instruments()).unwrap();
    assert_eq!(instruments.max_index(), Some(InstrumentIndex(2)));
    assert_eq!(
      instruments.get_name(InstrumentIndex(1)),
      Some(InstrumentName("Layered".to_owned()))
    );
    assert_eq!(
      instruments.snap_velocity(InstrumentIndex(0), Velocity(70)),
      Velocity(70)
    );
    assert_eq!(
      instruments.snap_velocity(InstrumentIndex(1), Velocity(70)),
      Velocity(60)
    );
    let mut velocity = Velocity(60);
    instruments.adjust_velocity(InstrumentIndex(1), &mut velocity, true, true);
    assert_eq!(velocity, Velocity(90));
    instruments.adjust_velocity(InstrumentIndex(0), &mut velocity, false, false);
    assert_eq!(velocity, Velocity(80));
  }

  #[test]
  fn direct_resolution_preserves_unknown_indices() {
    let direct = Instruments::DirectMapped(vec![]);
    assert_eq!(direct.resolve(InstrumentIndex(99), 127).unwrap(), (99, 127));
    assert_eq!(direct.max_index(), None);
  }

  #[test]
  fn custom_mappings_reject_invalid_configuration() {
    let base = custom_instruments();
    let mut cases = Vec::new();
    for (field, value) in [
      ("input_min", json!(108)),
      ("input_min", json!(-1)),
      ("input_max", json!(108)),
      ("target_instrument", json!(128)),
      ("output_start", json!(128)),
    ] {
      let mut invalid = base.clone();
      invalid["CustomMapped"][0]["mappings"][0][field] = value;
      cases.push(invalid);
    }
    for mappings in [
      json!([{ "input_min": 50, "input_max": 49, "target_instrument": 0, "output_start": 0 }]),
      json!([{ "input_min": 0, "input_max": 1, "target_instrument": 0, "output_start": 127 }]),
      json!([
        { "input_max": 30, "target_instrument": 0, "output_start": 0 },
        { "input_min": 30, "target_instrument": 0, "output_start": 0 }
      ]),
      json!([
        { "input_max": 30, "target_instrument": 0, "output_start": 0 },
        { "input_min": 32, "target_instrument": 0, "output_start": 0 }
      ]),
    ] {
      let mut invalid = base.clone();
      invalid["CustomMapped"][0]["mappings"] = mappings;
      cases.push(invalid);
    }
    for boundaries in [
      json!([0.0]),
      json!([1.0]),
      json!([0.5, 0.5]),
      json!([0.8, 0.2]),
    ] {
      let mut invalid = base.clone();
      invalid["CustomMapped"][1]["velocity_boundaries"] = boundaries;
      cases.push(invalid);
    }
    for mappings in [
      json!([]),
      json!([
        { "input_max": 20, "target_instrument": 0, "output_start": 0 },
        { "input_min": 21, "target_instrument": 0, "output_start": 0 }
      ]),
    ] {
      let mut invalid = base.clone();
      invalid["CustomMapped"][1]["mappings"] = mappings;
      cases.push(invalid);
    }
    for invalid in cases {
      assert!(
        serde_json::from_value::<Instruments>(invalid.clone()).is_err(),
        "{invalid}"
      );
      assert!(
        serde_json::from_str::<Instruments>(&invalid.to_string()).is_err(),
        "{invalid}"
      );
    }
  }

  #[test]
  fn app_state_deserialization_and_file_loading_validate_custom_instruments() {
    let mut song: Value = serde_json::from_str(include_str!("../../tests/test.json")).unwrap();
    let mut invalid = custom_instruments();
    invalid["CustomMapped"][1]["mappings"] = json!([]);
    song["instruments"] = invalid;
    let error = match serde_json::from_value::<crate::state::AppState>(song.clone()) {
      Ok(_) => panic!("invalid custom mapping was accepted"),
      Err(error) => error,
    };
    assert!(error.to_string().contains("Layered"));
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), song.to_string()).unwrap();
    assert!(crate::state::AppState::load_from_file(file.path()).is_err());
  }

  #[test]
  fn null_bounds_are_open_and_empty_custom_list_has_no_maximum() {
    let instruments: Instruments = serde_json::from_value(json!({
      "CustomMapped": [{
        "name": "Identity",
        "velocity_boundaries": [],
        "auto_stop_note": false,
        "mappings": [{
          "input_min": null, "input_max": null, "target_instrument": 127, "output_start": 0
        }]
      }]
    }))
    .unwrap();
    assert_eq!(
      instruments.resolve(InstrumentIndex(0), 107).unwrap(),
      (127, 107)
    );
    let empty: Instruments = serde_json::from_value(json!({ "CustomMapped": [] })).unwrap();
    assert_eq!(empty.max_index(), None);
  }

  #[test]
  fn direct_mapped_instruments_return_metadata_names() {
    let instruments = Instruments::DirectMapped(vec![
      InstrumentMetadata {
        name: InstrumentName("Snare".to_owned()),
        state: InstrumentState::On,
        velocity_boundaries: vec![],
      },
      InstrumentMetadata {
        name: InstrumentName("Kick".to_owned()),
        state: InstrumentState::On,
        velocity_boundaries: vec![],
      },
    ]);

    assert_eq!(
      instruments.get_name(InstrumentIndex(0)),
      Some(InstrumentName("Snare".to_owned()))
    );
    assert_eq!(
      instruments.get_name(InstrumentIndex(1)),
      Some(InstrumentName("Kick".to_owned()))
    );
    assert_eq!(instruments.get_name(InstrumentIndex(2)), None);
  }

  #[test]
  fn snapping_uses_nearest_layer_midpoint_and_breaks_ties_downward() {
    let instruments = Instruments::DirectMapped(vec![InstrumentMetadata {
      name: InstrumentName("Layered".to_owned()),
      state: InstrumentState::On,
      velocity_boundaries: vec![0.2, 0.4, 0.8],
    }]);

    for (input, expected) in [
      (0, 10),
      (10, 10),
      (20, 10),
      (30, 30),
      (40, 30),
      (60, 60),
      (70, 60),
      (80, 90),
      (90, 90),
      (99, 90),
    ] {
      assert_eq!(
        instruments.snap_velocity(InstrumentIndex(0), Velocity(input)),
        Velocity(expected)
      );
    }

    assert_eq!(
      instruments.snap_velocity(InstrumentIndex(1), Velocity(70)),
      Velocity(70)
    );
  }

  #[test]
  fn adjustment_moves_to_next_midpoint_in_requested_direction() {
    let instruments = Instruments::DirectMapped(vec![InstrumentMetadata {
      name: InstrumentName("Layered".to_owned()),
      state: InstrumentState::On,
      velocity_boundaries: vec![0.2, 0.4, 0.8],
    }]);

    for (input, increase, expected) in [
      (0, false, 10),
      (0, true, 10),
      (10, true, 30),
      (10, false, 10),
      (19, true, 30),
      (20, false, 10),
      (20, true, 30),
      (30, true, 60),
      (40, false, 30),
      (55, true, 60),
      (55, false, 30),
      (60, true, 90),
      (60, false, 30),
      (70, true, 90),
      (70, false, 60),
      (80, false, 60),
      (90, false, 60),
      (99, true, 90),
      (99, false, 90),
    ] {
      for small_step in [true, false] {
        let mut velocity = Velocity(input);
        instruments.adjust_velocity(InstrumentIndex(0), &mut velocity, increase, small_step);
        assert_eq!(velocity, Velocity(expected), "input {input}");
      }
    }
  }

  #[test]
  fn instruments_without_boundaries_use_full_velocity_resolution() {
    let instruments = Instruments::DirectMapped(vec![InstrumentMetadata {
      name: InstrumentName("Continuous".to_owned()),
      state: InstrumentState::On,
      velocity_boundaries: vec![],
    }]);

    for index in [InstrumentIndex(0), InstrumentIndex(1)] {
      assert_eq!(instruments.snap_velocity(index, Velocity(70)), Velocity(70));
      let mut velocity = Velocity(50);
      instruments.adjust_velocity(index, &mut velocity, true, true);
      assert_eq!(velocity, Velocity(51));
      instruments.adjust_velocity(index, &mut velocity, false, false);
      assert_eq!(velocity, Velocity(41));
    }
  }
}
