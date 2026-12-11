use std::process::Command;

use hyjack::state::AppState;
use hyjack::state::instruments::Instruments;

#[test]
fn converter_writes_a_loadable_stub() {
  let output = Command::new(env!("CARGO_BIN_EXE_hydrogen-to-hyjack"))
    .arg(concat!(
      env!("CARGO_MANIFEST_DIR"),
      "/examples/GMRockKit_template.h2song"
    ))
    .output()
    .unwrap();
  assert!(
    output.status.success(),
    "{}",
    String::from_utf8_lossy(&output.stderr)
  );
  let state: AppState = serde_json::from_slice(&output.stdout).unwrap();
  assert_eq!(state.song_title, "Untitled Song");
  assert_eq!(state.get_current_pattern().title, "Pattern 1");
  assert!(state.get_current_pattern().tracks.is_empty());
  let Instruments::DirectMapped(instruments) = state.instruments;
  assert_eq!(instruments.len(), 18);
  assert!(instruments[0].velocity_boundaries.is_empty());
}

#[test]
fn converter_imports_layers_with_multiple_samples() {
  let output = Command::new(env!("CARGO_BIN_EXE_hydrogen-to-hyjack"))
    .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/layered.h2song"))
    .output()
    .unwrap();
  assert!(
    output.status.success(),
    "{}",
    String::from_utf8_lossy(&output.stderr)
  );
  let state: AppState = serde_json::from_slice(&output.stdout).unwrap();
  assert_eq!(state.song_title, "Untitled Song");
  assert_eq!(state.initial_bpm.get(), 120);
  let Instruments::DirectMapped(instruments) = state.instruments;
  assert_eq!(instruments.len(), 2);
  assert_eq!(instruments[0].name.0, "Kick");
  assert_eq!(
    instruments[0].velocity_boundaries,
    [0.202899, 0.369565, 0.731884]
  );
  assert_eq!(instruments[1].name.0, "Stick");
  assert_eq!(
    instruments[1].velocity_boundaries,
    [0.188406, 0.402174, 0.597826, 0.782609]
  );
}

#[test]
fn converter_reports_cli_errors_without_output() {
  let output = Command::new(env!("CARGO_BIN_EXE_hydrogen-to-hyjack"))
    .output()
    .unwrap();
  assert!(!output.status.success());
  assert!(output.stdout.is_empty());
  assert!(String::from_utf8_lossy(&output.stderr).contains("usage:"));
}

#[test]
fn exports_a_playable_hydrogen_song_using_a_template() {
  let output = Command::new(env!("CARGO_BIN_EXE_hyjack-to-hydrogen"))
    .arg(concat!(
      env!("CARGO_MANIFEST_DIR"),
      "/examples/Were_not_gonna_take_it.json"
    ))
    .arg(concat!(
      env!("CARGO_MANIFEST_DIR"),
      "/examples/GMRockKit_template.h2song"
    ))
    .output()
    .unwrap();
  assert!(
    output.status.success(),
    "{}",
    String::from_utf8_lossy(&output.stderr)
  );
  let xml = std::str::from_utf8(&output.stdout).unwrap();
  let document = roxmltree::Document::parse(xml).unwrap();
  let root = document.root_element();
  let element = |name| {
    root
      .children()
      .find(|node| node.is_element() && node.tag_name().name() == name)
      .unwrap()
  };
  assert_eq!(element("name").text(), Some("We're not gonna take it"));
  assert_eq!(
    element("instrumentList")
      .children()
      .filter(roxmltree::Node::is_element)
      .count(),
    18
  );
  let groups: Vec<_> = element("patternSequence")
    .children()
    .filter(roxmltree::Node::is_element)
    .collect();
  assert_eq!(groups.len(), 10);
  let pattern_list = element("patternList");
  let patterns: Vec<_> = pattern_list
    .children()
    .filter(roxmltree::Node::is_element)
    .collect();
  let notes: Vec<_> = pattern_list
    .descendants()
    .filter(|node| node.is_element() && node.tag_name().name() == "note")
    .collect();
  assert!(patterns.len() > 1);
  assert!(notes.len() > 1);
  for node in patterns.into_iter().chain(notes).chain(groups) {
    assert!(
      node
        .next_sibling()
        .and_then(|sibling| sibling.text())
        .is_some_and(|text| text.contains('\n'))
    );
  }
}

#[test]
fn export_cli_reports_errors_without_output() {
  let output = Command::new(env!("CARGO_BIN_EXE_hyjack-to-hydrogen"))
    .output()
    .unwrap();
  assert!(!output.status.success());
  assert!(output.stdout.is_empty());
  assert!(String::from_utf8_lossy(&output.stderr).contains("usage:"));
}
