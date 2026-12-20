use anyhow::{Result, ensure};
use nonempty::NonEmpty;

use super::AppState;
use super::name::normalize_and_validate_name;

/// An edit request, resolved against the current document before it is applied.
#[derive(Debug)]
pub enum Command {
  RenameSong { title: String },
}

/// A concrete document change, independent of editor focus and external effects.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
  SongTitleChanged { before: String, after: String },
}

/// The changes belonging to one logical edit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Transaction {
  events: NonEmpty<Event>,
}

impl Command {
  /// Validate the request and produce a transaction, or none for a no-op.
  pub fn prepare(self, state: &AppState) -> Result<Option<Transaction>> {
    match self {
      Self::RenameSong { title } => {
        let after = normalize_and_validate_name("Song title", &title)?;
        if after == state.song_title {
          return Ok(None);
        }
        Ok(Some(Transaction {
          events: NonEmpty::new(Event::SongTitleChanged {
            before: state.song_title.clone(),
            after,
          }),
        }))
      }
    }
  }
}

impl Transaction {
  pub fn events(&self) -> impl Iterator<Item = &Event> {
    self.events.iter()
  }

  pub(super) fn apply_to(&self, state: &mut AppState) -> Result<()> {
    for event in &self.events {
      match event {
        Event::SongTitleChanged { before, after } => {
          ensure!(
            state.song_title == *before,
            "Song title has changed since the edit was prepared"
          );
          state.song_title.clone_from(after);
        }
      }
    }
    Ok(())
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::state::test_state;

  #[test]
  fn command_records_change_and_replays_without_session_state() {
    let mut state = test_state();
    let snapshot = serde_json::to_string(&state).unwrap();
    let transaction = state
      .execute(Command::RenameSong {
        title: "  New song  ".to_owned(),
      })
      .unwrap()
      .unwrap();
    assert_eq!(
      transaction.events().collect::<Vec<_>>(),
      vec![&Event::SongTitleChanged {
        before: "Test song".to_owned(),
        after: "New song".to_owned(),
      }]
    );
    assert_eq!(state.song_title(), "New song");

    let mut replay: AppState = serde_json::from_str(&snapshot).unwrap();
    replay.focus.row_index = 42;
    replay.apply_transaction(&transaction).unwrap();
    assert_eq!(replay.song_title(), state.song_title());
    assert_eq!(replay.focus.row_index, 42);
  }

  #[test]
  fn invalid_and_unchanged_commands_do_not_change_state() {
    let mut state = test_state();
    assert!(
      state
        .execute(Command::RenameSong {
          title: "  Test song ".to_owned(),
        })
        .unwrap()
        .is_none()
    );
    assert!(
      state
        .execute(Command::RenameSong {
          title: "invalid@title".to_owned(),
        })
        .is_err()
    );
    assert_eq!(state.song_title(), "Test song");
  }

  #[test]
  fn stale_transaction_fails_without_applying_earlier_events() {
    let mut state = test_state();
    let transaction = Transaction {
      events: NonEmpty::from_vec(vec![
        Event::SongTitleChanged {
          before: "Test song".to_owned(),
          after: "First".to_owned(),
        },
        Event::SongTitleChanged {
          before: "Stale".to_owned(),
          after: "Second".to_owned(),
        },
      ])
      .unwrap(),
    };
    assert!(state.apply_transaction(&transaction).is_err());
    assert_eq!(state.song_title(), "Test song");
  }
}
