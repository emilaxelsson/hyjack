# Event-based internal model

## Goal and scope

Route document edits through an event-based model that will make undo/redo and
unsaved-change detection easier to add later. Do not implement either feature,
event history, or quit prompts in this work. Keep the existing JSON song format
and converter behavior.

## Design

- Distinguish commands from events. A command expresses an edit, resolves focus
  into explicit targets, validates the request, and produces concrete changes.
  An event records what changed, including the before and after values needed
  for future work. Applying events must not depend on focus, time, or I/O.
- Apply each logical edit as an atomic transaction. Invalid edits and semantic
  no-ops produce no document event. Compound operations such as renaming a
  pattern and updating all of its sequence references form one transaction.
- Keep document-editing logic in one place: commands determine the changes and
  event application performs the mutations. Existing editing methods may
  temporarily delegate during migration, but remove redundant mutation paths
  rather than maintaining parallel implementations.
- Treat song contents and the persisted loop region as document data.
  Navigation, focus, editor settings, viewports, playback, and MIDI are
  session behavior, not document edits. Preserve the existing serialized focus
  fields and their load/save behavior without treating navigation as an edit.
  Apply cursor and viewport effects separately from document events.
- Loading establishes the initial snapshot rather than producing edit events.
  Continue to support the existing public use cases, including song conversion.

## Migration

1. Define the command, event, and transaction boundary around the existing
   state. Use explicit targets and concrete before/after values; do not make
   replay depend on the current focus. Restrict direct document mutation as
   callers migrate, while preserving read access.
2. Move slot edits, including note and effect entry, adjustment, and deletion,
   through the boundary. Preserve effect retention, digit-entry behavior, note
   audition, and cursor stepping.
3. Move sequence and pattern edits through the same boundary: sequence moves,
   duplication and removal; pattern insertion, duplication, deletion and
   rename; and explicit or implicit loop-region changes. Include dialog
   submission and confirmed deletion. Preserve validation and nonempty-song
   invariants.
4. Handle save normalization explicitly. Saving currently prunes empty tracks
   and notes and snaps layered velocities in the editor before writing, even
   if the write fails. Preserve that behavior while routing semantic changes
   through transactions and avoiding events for representation-only changes.
   Preserve saving during playback and keep playback and MIDI side effects out
   of event application.
5. Remove obsolete direct-edit paths and ensure application document changes
   cannot bypass the boundary. Keep navigation and read-only helpers where
   appropriate; avoid duplicating functionality between state and events.

## Verification

- Add focused tests for applying and replaying transactions from a loaded
  snapshot, atomic compound edits, repeated pattern references, no-ops and
  rejected edits.
- Cover save normalization, failed saves, active playback, and existing JSON
  load/save and converter compatibility.
- Run `cargo build`, `cargo +nightly fmt`, `cargo clippy`, and `cargo test`,
  addressing warnings and errors.

## Status

Steps 1-5 complete:

- Added `src/state/edit.rs` with commands, concrete before/after events, and
  nonempty transactions. `AppState::execute` prepares and applies a command;
  `AppState::apply_transaction` supports replay and rejects stale events.
- Migrated song-title renaming as the first vertical slice. The title is now
  private with a read-only `song_title()` accessor; the existing `rename_song`
  method delegates to the command path and discards the returned transaction.
- Slot editing now uses `Command::EditSlot`, an explicit `SlotTarget`, and
  concrete `Event::SlotChanged` before/after values. Focused note and effect
  entry, adjustment, bounds and deletion delegate to this boundary. Note and
  effect retention, digit-entry timing, audition and cursor stepping remain
  unchanged; session effects are not replayed with document events.
- Single-event transactions apply without cloning the whole state; multi-event
  transactions are staged on a clone for atomicity. Each event must validate
  every fallible condition before mutating, including when adding event types.
- Focused editing methods currently discard transactions for compatibility.
- Added tests for slot replay from a serialized snapshot, repeated pattern
  references, effect retention, sparse storage, no-ops, invalid targets, and
  stale and atomic transactions. Existing UI tests cover audition, stepping,
  effect entry and digit behavior.
- Sequence moves, duplication, removal, and loop-region edits now use
  `Command::EditSequence`. Pattern insertion, duplication, deletion, and rename
  use explicit-target commands and concrete sequence/pattern events. Pattern
  rename and deletion update all references atomically; deletion clears the
  persisted loop. Dialog submission and confirmed deletion use these paths.
- Sequence events exclude focus; focused wrappers apply cursor changes
  separately, including when swapping identical titles is a document no-op.
  Existing sequence mutation helpers are crate-private for command preparation.
  Added tests for replay, repeated references, loop changes, stale compound
  edits, invalid requests, and no-ops.
- Save normalization prunes trailing empty tracks and notes without events,
  then uses `Command::NormalizeVelocities` to record changed notes as one
  transaction. `AppState::normalize_for_save` returns that transaction;
  `save_to_file` discards it for compatibility and normalizes before writing,
  including on failed saves. Note-offs and playback/MIDI behavior are preserved.
- Pattern-event stale checks compare document contents independently of
  trailing empty storage, so later pattern edits replay after normalization
  without requiring compaction events. Tests cover replay, stale atomic edits,
  no-ops, failed saves, active playback, and existing load/save behavior.
- Document fields on `AppState` are private and exposed through read-only
  accessors. Removed the redundant `Pattern::set_note` method, restricted slot
  mutation helpers, and made storage-pruning helpers private. Production
  callers use commands and transactions for document edits.
- Sequence navigation and `sequence_focus_mut` change session focus without
  changing sequence document data; serialized focus behavior is preserved.
  Loading establishes a snapshot, save compaction remains representation-only,
  and test-only mutable accessors support fixture setup. Rust module privacy
  still permits mutation inside the state module itself.
- Added compile-fail tests for direct sequence and pattern mutation and tests
  for navigation and persisted focus. Updated playback, UI and converters to
  use read-only accessors and adapted their fixtures.
- No history, undo/redo, dirty tracking, or quit prompt was implemented.
- The latest commit is `b98954f` (`Restrict document edits to transaction
  boundary`). The worktree has no tracked changes; existing untracked
  `.vscode/`, `TODO.md`, `archive/` and `bug/` were left untouched.
- Validation after the Rust improvements: `cargo build`, `cargo +nightly fmt`,
  `cargo clippy`, and `cargo test` passed without warnings. The user
  subsequently adjusted the test-fixture comment and amended the commit,
  including formatting in `src/main.rs`; validation was not rerun afterward.
