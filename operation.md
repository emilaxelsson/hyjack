# Operational details

This file documents some details about how Hyjack works.



## Effect categories

Slots can have effects, and these are divided into two categories:

  * **Note effects** affect individual notes. Currently: `Delay`, `Advance`.
  * **Song effects** affect more than an individual note. Currently: `SetTempo`.

This distinction is relevant for explaining some aspects of how editing works.



## Deletion in the pattern panel

Without an active selection:

  * `Delete` in the effect column removes only the effect of the focused slot.
  * `Delete` in another column removes the note and [note effects](#effect-categories), but preserves [song effects](#effect-categories). An effect-only slot is unchanged.
  * `Ctrl+Delete` clears the entire slot, including any effect.

With an active selection:

  * `Delete` removes all notes and [note effects](#effect-categories), including in effect-only slots. [Song effects](#effect-categories) are preserved.
  * `Ctrl+Delete` clears every selected slot, including any effects.



## Copy, cut and paste in the pattern panel

  * Hold `Shift` while navigating to select an inclusive rectangle of rows and tracks within the current pattern. Tracks are always selected full-width.
  * `Esc` clears the selection, as does navigation without `Shift` or `Shift+Tab` (previous track).
  * `Ctrl+C` copies the selection, or the whole focused slot if nothing is selected. `Ctrl+X` copies and clears the source, including all effects.
  * Copy and cut include empty slots, effect-only slots and all note attributes.
  * Copy, cut and paste do not distinguish between note and song effects; they operate on the entire slot content.
  * Paste starts at the cursor row and track, ignoring the focused column and any selection. Pasted content is clipped to the pattern's existing rows and tracks; any excess is discarded.
  * `Ctrl+V` replaces whole destination slots; empty source slots clear them.
  * `Ctrl+Shift+V` skips empty source slots and replaces whole slots otherwise; it does not merge individual attributes.
  * Clipboard failures and invalid data are reported without changing the song. Cut clears the source only after copying succeeds.



## Element editing in the pattern panel

  * Adjustments apply independently, without making values equal. The selection and cursor remain in place.
  * Only existing elements are edited; empty slots and missing elements remain unchanged.
  * Copying note attributes leaves the editor settings unchanged if the cursor slot has no note; it does not change other selected slots.
  * Each adjustment is atomic. Consecutive adjustments in the same editing session form one undoable group unless interrupted; a group with no net change leaves no history entry.
