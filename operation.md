# Operational details

This file documents some details about how Hyjack works.

  * It should *only* cover *behaviors*, not implementation details, design choices, etc.
  * It should not cover usage instructions (those belong in [README.md](README.md)).



## Effect categories

Slots can have effects, and these are divided into two categories:

  * **Note effects** affect individual notes. Currently: `Delay`, `Advance`.
  * **Song effects** affect more than an individual note. Currently: `SetTempo`.

This division is relevant for explaining some aspects of how editing works.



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



## Undo and redo

Undo history is kept only for the current session. History descriptions capture names and positions at edit time. Displayed rows and sequence positions are one-based; pattern insertions identify the sequence entry they follow, and velocity normalization reports the number of changed slots.

Undo and redo restore the affected location when it is known:

  * Slot edits restore the track, row and focused sequence occurrence, even when a pattern appears multiple times.
  * Sequence edits restore the positions from before or after the edit. If an entry was removed, focus moves to a nearby remaining position. A unique sequence title moved to the pool remains focusable there.
  * Clipboard edits restore the cursor position from which they were issued, even when that slot was unchanged.

A selection is restored only when its pattern, cursor and bounds are compatible with the restored location. If no location is available or its pattern no longer matches, focus is left unchanged apart from bounds clamping. Song-wide edits, including save normalization, have no single focus location. After a successful undo or redo without a usable location, a banner is shown.



## Instrument mute and solo

Each instrument is `On`, `Mute`, or `Solo`. Muting or soloing replaces its previous state; toggling the same state again restores `On`. Multiple instruments can be soloed. If any instrument is soloed, only soloed instruments are audible; otherwise all except muted instruments are audible. This is decided by Hyjack instrument index before custom pitch mapping, even if instruments share a target. Unconfigured direct-mapped indices remain audible unless a solo is active.

Changes are song edits: they mark the song dirty, are saved with it, and can be undone or redone when playback is stopped. During playback they affect subsequent scheduled note-ons and note-offs immediately, including delayed and looped notes. They do not stop notes already sounding; a suppressed note-off can leave a note sounding until the synthesizer stops it. Existing auto-stop tracking is retained for later audible notes. Keyboard note preview is unaffected.

Timing and song effects, including tempo effects on inaudible notes, still apply. Hydrogen export uses the same audibility rule and omits inaudible notes before mapping and conflict checks; the template's instrument entries remain intact.



## Auto-stop in Hydrogen export

For a custom instrument with `auto_stop_note` enabled, playback stops its previous note before playing the next one. Hydrogen export preserves this behavior in the following way:

  * **Different Hydrogen instruments for the two sequential notes:**\
    A note-off for the previous instrument and pitch is placed at the time of the new note.
  * **Same Hydrogen instrument for the two sequential notes:**\
    Rely on Hydrogen's auto-stop behavior. This only works if the template instrument's "Auto-Stop Note" setting is enabled. Note that two notes can map to the same Hydrogen instrument when the pitches differ.

For example, if two bass notes map to different Hydrogen instruments, the exported song explicitly stops the first instrument when the second note begins. If both map to the same Hydrogen instrument, that instrument must have "Auto-Stop Note" enabled in the template so that Hydrogen automatically stops the previous note. Export does not change the template setting.

In the template's XML, the setting is `isStopNote`. A missing or empty value is treated as enabled; otherwise, only the exact value `true` enables it.

### When export reports a conflict

Hydrogen note-offs and auto-stop release all sounding notes on the target instrument, not just one pitch. If two Hyjack instruments map to the same Hydrogen instrument, one of them can therefore stop the other's notes. Hydrogen also does not guarantee the order of events at the same tick.

Due to these limitations, the Hydrogen export reports an error when it cannot preserve the notes' behavior, for example when a stop would affect another sounding note or simultaneous events have an ambiguous order. For these checks, notes may be considered sounding until a matching note-off, even if their samples have already decayed.



## JSON representation

When loading a song, Hyjack rejects unknown fields, including in patterns, notes, sequence, and focus. A song containing fields added by a newer version may therefore require that version to open.

Each instrument in either `DirectMapped` or `CustomMapped` may have a `state` field with the exact string value `"On"`, `"Mute"`, or `"Solo"`. A missing field defaults to `"On"`.
