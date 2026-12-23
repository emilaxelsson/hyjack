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
