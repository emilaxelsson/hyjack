use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use hyjack::state::AppState;
use hyjack::state::instruments::Instruments;

const EXAMPLE_SONG: &str = concat!(
  env!("CARGO_MANIFEST_DIR"),
  "/examples/Were_not_gonna_take_it.json"
);
const EXAMPLE_TEMPLATE: &str = concat!(
  env!("CARGO_MANIFEST_DIR"),
  "/examples/GMRockKit_template.h2song"
);

fn export(template: &Path, destination: &Path) -> Output {
  Command::new(env!("CARGO_BIN_EXE_hyjack-to-hydrogen"))
    .arg(EXAMPLE_SONG)
    .arg("-t")
    .arg(template)
    .arg("-o")
    .arg(destination)
    .output()
    .unwrap()
}

fn assert_success(output: &Output) {
  assert!(
    output.status.success(),
    "{}",
    String::from_utf8_lossy(&output.stderr)
  );
}

fn import(template: &Path) -> AppState {
  let output = Command::new(env!("CARGO_BIN_EXE_hydrogen-to-hyjack"))
    .arg(template)
    .output()
    .unwrap();
  assert_success(&output);
  serde_json::from_slice(&output.stdout).unwrap()
}

fn child<'a, 'input>(root: roxmltree::Node<'a, 'input>, name: &str) -> roxmltree::Node<'a, 'input> {
  root
    .children()
    .find(|node| node.is_element() && node.tag_name().name() == name)
    .unwrap()
}

#[test]
fn converter_writes_a_loadable_stub() {
  let state = import(Path::new(EXAMPLE_TEMPLATE));
  assert_eq!(state.song_title(), "Untitled Song");
  assert_eq!(state.get_current_pattern().title, "Pattern 1");
  assert!(state.get_current_pattern().tracks.is_empty());
  let Instruments::DirectMapped(instruments) = state.instruments() else {
    panic!("Hydrogen import should use direct mappings");
  };
  assert_eq!(instruments.len(), 18);
  assert!(instruments[0].velocity_boundaries.is_empty());
}

#[test]
fn converter_imports_layers_with_multiple_samples() {
  let state = import(Path::new(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/layered.h2song"
  )));
  assert_eq!(state.song_title(), "Untitled Song");
  assert_eq!(state.initial_bpm().get(), 120);
  let Instruments::DirectMapped(instruments) = state.instruments() else {
    panic!("Hydrogen import should use direct mappings");
  };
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
  let directory = tempfile::tempdir().unwrap();
  let output_path = directory.path().join("output.h2song");
  let output = export(Path::new(EXAMPLE_TEMPLATE), &output_path);
  assert_success(&output);
  assert!(output.stdout.is_empty());
  let xml = fs::read_to_string(output_path).unwrap();
  let document = roxmltree::Document::parse(&xml).unwrap();
  let root = document.root_element();
  assert_eq!(child(root, "name").text(), Some("We're not gonna take it"));
  assert_eq!(
    child(root, "instrumentList")
      .children()
      .filter(roxmltree::Node::is_element)
      .count(),
    18
  );
  let groups: Vec<_> = child(root, "patternSequence")
    .children()
    .filter(roxmltree::Node::is_element)
    .collect();
  assert_eq!(groups.len(), 10);
  let pattern_list = child(root, "patternList");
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
  // Generated entries should remain on separate lines in the exported XML.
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
fn export_can_replace_its_template() {
  let directory = tempfile::tempdir().unwrap();
  let template = directory.path().join("template.h2song");
  let separate_output = directory.path().join("separate.h2song");
  fs::copy(EXAMPLE_TEMPLATE, &template).unwrap();
  // The separate export is a reference for replacing the original template.
  let output = Command::new(env!("CARGO_BIN_EXE_hyjack-to-hydrogen"))
    .arg("--output")
    .arg(&separate_output)
    .arg("--template")
    .arg(&template)
    .arg("--")
    .arg(EXAMPLE_SONG)
    .output()
    .unwrap();
  assert_success(&output);
  let output = export(&template, &template);
  assert_success(&output);
  assert_eq!(
    fs::read(template).unwrap(),
    fs::read(separate_output).unwrap()
  );
  assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 2);
}

#[test]
fn failed_export_preserves_existing_output() {
  let directory = tempfile::tempdir().unwrap();
  let template = directory.path().join("template.h2song");
  fs::write(&template, "not valid XML").unwrap();
  let output = export(&template, &template);
  assert!(!output.status.success());
  assert_eq!(fs::read_to_string(template).unwrap(), "not valid XML");
  assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);
}

#[test]
fn failed_custom_mapping_export_reports_context_and_preserves_output() {
  let directory = tempfile::tempdir().unwrap();
  let input = directory.path().join("input.json");
  let destination = directory.path().join("output.h2song");
  let original: serde_json::Value = serde_json::from_str(include_str!("test.json")).unwrap();
  for (instrument_index, mappings, expected) in [
    (
      0,
      serde_json::json!([{ "input_max": 35, "target_instrument": 0, "output_start": 0 }]),
      "no mapping for pitch 36",
    ),
    (
      1,
      serde_json::json!([{ "target_instrument": 0, "output_start": 0 }]),
      "custom instrument 1 is not configured",
    ),
    (
      0,
      serde_json::json!([{ "target_instrument": 127, "output_start": 0 }]),
      "no template instrument at index 127",
    ),
  ] {
    let mut song = original.clone();
    song["patterns"][0]["tracks"][0]["notes"][0]["instrument"] = instrument_index.into();
    song["instruments"] = serde_json::json!({
      "CustomMapped": [{
        "name": "Kit", "velocity_boundaries": [], "auto_stop_note": false, "mappings": mappings
      }]
    });
    fs::write(&input, song.to_string()).unwrap();
    fs::write(&destination, "original output").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_hyjack-to-hydrogen"))
      .arg(&input)
      .arg("-t")
      .arg(EXAMPLE_TEMPLATE)
      .arg("-o")
      .arg(&destination)
      .output()
      .unwrap();
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("pattern \"Intro A\", row 0"), "{error}");
    assert!(error.contains(expected), "{error}");
    assert_eq!(fs::read_to_string(&destination).unwrap(), "original output");
  }
}

#[test]
fn unrepresentable_auto_stop_preserves_existing_output() {
  let directory = tempfile::tempdir().unwrap();
  let input = directory.path().join("input.json");
  let destination = directory.path().join("output.h2song");
  let mut song: serde_json::Value = serde_json::from_str(include_str!("test.json")).unwrap();
  song["instruments"] = serde_json::json!({
    "CustomMapped": [{
      "name": "Kit",
      "velocity_boundaries": [],
      "auto_stop_note": true,
      "mappings": [{ "target_instrument": 0, "output_start": 0 }]
    }]
  });
  let first = serde_json::json!({
    "octave": 3, "semitone": 0, "instrument": 0, "velocity": 75, "effect": null
  });
  song["patterns"][0]["tracks"] = serde_json::json!([{ "notes": [first, first] }]);
  song["sequence"]["end_of_song"] = 0.into();
  fs::write(&input, song.to_string()).unwrap();
  fs::write(&destination, "original output").unwrap();
  let output = Command::new(env!("CARGO_BIN_EXE_hyjack-to-hydrogen"))
    .arg(&input)
    .arg("-t")
    .arg(EXAMPLE_TEMPLATE)
    .arg("-o")
    .arg(&destination)
    .output()
    .unwrap();
  assert!(!output.status.success());
  assert!(String::from_utf8_lossy(&output.stderr).contains("indeterminate playback order"));
  assert_eq!(fs::read_to_string(destination).unwrap(), "original output");
}

#[test]
fn failed_output_replacement_cleans_up_temporary_file() {
  let directory = tempfile::tempdir().unwrap();
  let destination = directory.path().join("output.h2song");
  // A directory at the destination makes the final rename fail.
  fs::create_dir(&destination).unwrap();
  let output = export(Path::new(EXAMPLE_TEMPLATE), &destination);
  assert!(!output.status.success());
  assert!(String::from_utf8_lossy(&output.stderr).contains("replacing"));
  assert!(destination.is_dir());
  assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);
}

#[cfg(unix)]
#[test]
fn export_preserves_output_symlink_and_permissions() {
  use std::os::unix::fs::{PermissionsExt, symlink};

  let directory = tempfile::tempdir().unwrap();
  let template = directory.path().join("template.h2song");
  let link = directory.path().join("link.h2song");
  fs::copy(EXAMPLE_TEMPLATE, &template).unwrap();
  fs::set_permissions(&template, fs::Permissions::from_mode(0o640)).unwrap();
  symlink(&template, &link).unwrap();
  let output = export(&link, &link);
  assert_success(&output);
  assert!(fs::symlink_metadata(link).unwrap().file_type().is_symlink());
  assert_eq!(
    fs::metadata(&template).unwrap().permissions().mode() & 0o777,
    0o640
  );
  let xml = fs::read_to_string(template).unwrap();
  let document = roxmltree::Document::parse(&xml).unwrap();
  assert_eq!(
    document
      .root_element()
      .children()
      .find(|node| node.has_tag_name("name"))
      .unwrap()
      .text(),
    Some("We're not gonna take it")
  );
}

#[cfg(unix)]
#[test]
fn new_output_uses_normal_file_permissions() {
  use std::os::unix::fs::PermissionsExt;

  let directory = tempfile::tempdir().unwrap();
  let output_path = directory.path().join("output.h2song");
  let comparison = directory.path().join("comparison");
  // Compare with a normally created file so the test respects the process umask.
  fs::File::create(&comparison).unwrap();
  let output = export(Path::new(EXAMPLE_TEMPLATE), &output_path);
  assert_success(&output);
  assert_eq!(
    fs::metadata(output_path).unwrap().permissions().mode() & 0o777,
    fs::metadata(comparison).unwrap().permissions().mode() & 0o777
  );
}

#[test]
fn export_cli_reports_errors_without_output() {
  let directory = tempfile::tempdir().unwrap();
  let destination = directory.path().join("output.h2song");
  let destination = destination.to_str().unwrap();
  let cases: &[(&str, &[&str])] = &[
    ("no arguments", &[]),
    ("missing output", &[EXAMPLE_SONG, "-t", EXAMPLE_TEMPLATE]),
    ("missing template", &[EXAMPLE_SONG, "-o", destination]),
    (
      "positional template",
      &[EXAMPLE_SONG, EXAMPLE_TEMPLATE, "-o", destination],
    ),
    ("missing template value", &[EXAMPLE_SONG, "-t"]),
    (
      "option in place of template value",
      &[EXAMPLE_SONG, "-t", "-o", destination],
    ),
    (
      "duplicate template",
      &[
        EXAMPLE_SONG,
        "-t",
        EXAMPLE_TEMPLATE,
        "--template",
        EXAMPLE_TEMPLATE,
        "-o",
        destination,
      ],
    ),
    (
      "missing output value",
      &[EXAMPLE_SONG, "-t", EXAMPLE_TEMPLATE, "-o"],
    ),
    (
      "duplicate output",
      &[
        EXAMPLE_SONG,
        "-t",
        EXAMPLE_TEMPLATE,
        "-o",
        destination,
        "--output",
        "two",
      ],
    ),
    (
      "unknown option",
      &[EXAMPLE_SONG, "-t", EXAMPLE_TEMPLATE, "--unknown", "one"],
    ),
  ];
  for (reason, args) in cases {
    let output = Command::new(env!("CARGO_BIN_EXE_hyjack-to-hydrogen"))
      .args(*args)
      .output()
      .unwrap();
    assert!(!output.status.success(), "{reason}: {args:?}");
    assert!(output.stdout.is_empty(), "{reason}: {args:?}");
    assert!(
      String::from_utf8_lossy(&output.stderr).contains("usage:"),
      "{reason}: {args:?}"
    );
    assert!(!Path::new(destination).exists(), "{reason}: {args:?}");
  }
}
