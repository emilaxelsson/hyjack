# Edit multiple elements

## Task

Pressing enter during selection should enter element editing for all selected slots. The focused element at the cursor determines which element is edited in each slot. `Ctrl+Enter` during element editing should copy the attributes of the focused note.

Try to isolate the concept of "element editing" (for event handling, rendering, etc.) so that it works both for the single- and multi-slot cases.


## Intended behavior and assumptions

- `Enter` edits the focused column in every slot of the current selection, or
  just the focused slot when there is no selection. The selection and cursor
  stay in place when entering and leaving element editing.
- Apply each adjustment independently, using the existing single-slot rules:
  `Up`/`Down`, `PgUp`/`PgDown`, and `Home`/`End` retain their current steps,
  bounds, and instrument-specific velocity behavior. Values are not made equal.
- Empty slots remain empty. Note, instrument, and velocity edits skip
  effect-only slots; effect edits apply to existing effects, including
  effect-only slots, and do not create missing effects. An empty or inapplicable
  selection can still enter editing mode, but adjustments have no effect.
- `Enter` or `Esc` exits editing. `Ctrl+Enter` copies the cursor slot's note
  attributes to the editor settings and exits, as it does today; it does not
  copy attributes to other selected slots. If there is no focused note, the
  settings remain unchanged.
- Each adjustment is atomic across the selection. Consecutive adjustments in
  the same editing session form one undoable group, just as for one slot;
  intervening operations end the group according to the existing rules. A group
  with no net document change leaves no history entry.

## Steps

1. Extract a shared description of the element-editing target: the focused
   column and either the selected rectangle or the focused slot. Keep it
   session-only and use the same target interpretation for input and rendering.
2. Extend the existing slot-edit preparation to apply the same adjustment or
   bound operation to each target slot. Reuse the current per-slot logic,
   prepare only changed slot events, and apply them as one atomic transaction.
   Preserve the cursor's sequence occurrence and position for undo/redo.
3. Extend edit-group coalescing to merge multi-slot transactions across
   successive adjustments, including slots that change on only some keypresses
   and slots that return to their original values. Preserve single-slot
   behavior, no-op handling, redo branching, and existing group boundaries.
4. Route both single- and multi-slot editing through the shared event handling.
   Keep selection, focused-note copying, dialog and playback restrictions, and
   global shortcuts consistent with existing behavior.
5. Update pattern rendering to distinguish the elements being edited across
   the selection while preserving the selection highlight, cursor visibility,
   scrolling, and inactive-panel styles.
6. Update the keyboard controls in `README.md` and add a new element-editing
   section to `operation.md` describing single- and multi-slot behavior.

## Verification

- Test every column and adjustment key across forward and reverse selections,
  multiple tracks, empty slots, notes without effects, and effect-only slots.
  Include bounds, mixed values, per-instrument velocity behavior, and selections
  whose cursor slot is empty.
- Test entry and exit, retained selection and cursor, single-slot regression,
  and `Ctrl+Enter` with and without a focused note.
- Test atomic undo/redo, repeated adjustments with changing sets of affected
  slots, partial and complete returns to original values, no-ops, history
  branching, and existing group boundaries.
- Test rendering of selected editing targets and cursor under scrolling, and
  verify the existing dialog and playback restrictions.
- Run `cargo build`, `cargo +nightly fmt`, `cargo clippy`, and `cargo test`;
  address warnings or errors caused by the changes.

## Status

- Step 1: complete. The shared session-only target resolves the focused column
  and selection or cursor slot; existing input and rendering use it without
  changing single-slot behavior. Build, formatting, Clippy, and tests passed.
- Step 2: complete. Element adjustments and bounds prepare changed slots as
  one transaction, retaining the cursor's sequence occurrence and position.
  Build, formatting, Clippy, and tests passed.
- Step 3: complete. Consecutive transactions for the same element target merge
  their changed slots, discard net-zero events, and retain history boundaries
  and cursor focus. Build, formatting, Clippy, and tests passed.
- Step 4: complete. Element-editing keys apply to the shared target, retaining
  selection, focused-note copying, restrictions, and shortcuts. Build,
  formatting, Clippy, and tests passed.
- Step 5: complete. The edited column is underlined across the target rectangle,
  preserving selection and focused-row backgrounds, scrolling, cursor
  visibility, and inactive-panel styles. Build, formatting, Clippy, and tests
  passed.
- Step 6: complete. The keyboard controls and operational details describe
  single- and multi-slot element editing. Build, formatting, Clippy, and tests
  passed. No steps remain.
