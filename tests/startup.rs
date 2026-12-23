use std::fs;
use std::process::Command;

#[test]
fn missing_song_is_reported_before_midi_selection() {
  let directory = tempfile::tempdir().unwrap();
  let path = directory.path().join("missing.json");
  let expected_error = fs::read_to_string(&path).unwrap_err().to_string();

  let output = Command::new(env!("CARGO_BIN_EXE_hyjack"))
    .arg(path)
    .output()
    .unwrap();

  assert!(!output.status.success());
  assert!(output.stdout.is_empty());
  assert!(String::from_utf8_lossy(&output.stderr).contains(&expected_error));
}

#[test]
fn invalid_song_is_reported_before_midi_selection() {
  let directory = tempfile::tempdir().unwrap();
  let path = directory.path().join("invalid.json");
  fs::write(&path, "not json").unwrap();

  let output = Command::new(env!("CARGO_BIN_EXE_hyjack"))
    .arg(path)
    .output()
    .unwrap();

  assert!(!output.status.success());
  assert!(output.stdout.is_empty());
  assert!(String::from_utf8_lossy(&output.stderr).contains("expected ident at line 1 column 2"));
}
