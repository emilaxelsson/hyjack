# Copy/paste

## Task

Implement copy/paste functionality for the pattern editor.

Holding `Shift` while moving around in the pattern editor should select a region for copying or cutting.

  * `Ctrl+C` – Copy the selected region to the clipboard.
  * `Ctrl+X` – Cut the selected region to the clipboard.
  * `Ctrl+V` – Paste the clipboard content at the current cursor position while *removing* any existing content underneath.
  * `Ctrl+Shift+V` – Paste the clipboard content at the current cursor position *mixing* with any existing content underneath.

Selection always covers whole track columns. For example, pressing `Shift` and moving down while at the velocity column, will select the entire entire track (note + velocity + effet) for the two affected rows. As soon as the selection covers another track, that track will also be fully included, for the rows in question.

Selection can never span more than one pattern at a time.

## Intended behavior and assumptions

- Selection is a session-only rectangle covering whole tracks and inclusive row endpoints. Shift navigation extends it without crossing the current pattern's boundaries.
- Preserve `Shift+Tab` as previous-track navigation rather than selection. Navigation without Shift clears the selection; without a selection, copy and cut use the whole slot at the cursor.
- Use the system clipboard, allowing compatible data to be shared between Hyjack instances. Preserve complete slots, including notes, instruments, velocities, effects, and empty slots.
- Paste starts at the current row and track and clips content beyond the destination pattern's existing rows and tracks. Normal paste replaces all destination slots, including clearing slots corresponding to empty source slots. Mix-paste skips empty source slots; non-empty source slots replace destination slots.
- Cut and paste are atomic, undoable document edits. Copy is not a document edit. Clipboard errors or invalid clipboard data must be reported without partially changing the document.

## Steps

1. Add session-only selection state and update pattern navigation to maintain an anchor and cursor endpoint. Constrain Shift navigation to the current pattern, preserve existing `Shift+Tab` behavior, and clear selection on unshifted navigation.
2. Highlight the selected rows and whole tracks in the pattern panel while preserving cursor visibility, scrolling, and existing focus styles.
3. Add a validated system-clipboard representation for rectangular slot data. Report clipboard access and decoding errors, and do not cut unless copying to the clipboard succeeds.
4. Implement cut, replace-paste, and mix-paste using the existing command and transaction infrastructure. Clip to destination bounds and record each successful document-changing operation as one undoable transaction.
5. Dispatch the shortcuts in pattern-edit mode without disrupting unmodified keys, dialogs, playback restrictions, or existing navigation. Update the keyboard controls documentation.

## Verification

- Test selection in both directions, whole-track coverage, pattern boundaries, clearing, and existing `Shift+Tab` behavior.
- Test copy and cut with and without selection, clipboard failures and invalid data, and preservation of empty slots and effect-only slots.
- Test both paste modes, occupied destinations, clipping, no-ops, and atomic undo/redo.
- Run `cargo build`, `cargo +nightly fmt`, `cargo clippy`, and `cargo test`; address warnings or errors caused by the changes.

## Current status

- Step 1 complete: selection tracks inclusive row and whole-track bounds, stays within the current sequence entry, and is not saved or recorded in undo history. Shift navigation extends the selection; ordinary navigation and `Shift+Tab` clear it.
- Step 2 complete: selected slots are highlighted across whole tracks and inclusive rows using background colors, with distinct focused-row colors and cursor visibility preserved. Highlighting follows the pattern viewport when scrolling.
- Step 3 complete: a versioned system-clipboard format captures selected rectangles or the focused slot, including empty and effect-only slots. Clipboard access and decoding return errors, and malformed rectangles and out-of-range slot values are rejected. The clipboard handle must remain alive during the application session.
- Step 4 complete: cut copies before clearing; replace-paste and mix-paste clip to existing rows and tracks. Document-changing operations are atomic, undoable transactions; no-ops preserve history.
- Step 5 complete: pattern-edit shortcuts dispatch clipboard operations and report failures in error banners. Dialogs and other modes retain their existing handling.
- Verified selection navigation, highlighting, clipboard round trips and failures, cut and paste modes, clipping, no-ops, undo/redo, and shortcut dispatch. `cargo build`, `cargo +nightly fmt`, `cargo clippy`, and `cargo test` all passed. Clipboard tests use a test backend; system clipboard interoperability has not been tested interactively.
