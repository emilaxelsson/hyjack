# Mute and solo implementation plan

## Task

`Ctrl+m` should bring up the list of instruments.

  * To mute an instrument, select it from the list and press `m`.
  * To solo an instrument, select it from the list and press `s`.
  * Press `Esc` to close the list.

Mute and solo are exclusive for each instrument.

Muted instruments:

  * Don't emit MIDI events during playback.
  * Are not included in the Hydrogen export.

Implementation:

  * Mute/solo should be saved with the song. Use a Rust enum instead of booleans (e.g. `On`, `Mute`, `Solo`).
  * The instrument list can be an alternative full-screen view.

## Intended behavior

- Each instrument has one state: `On`, `Mute`, or `Solo`. Pressing `m` toggles
  `Mute`/`On`, and `s` toggles `Solo`/`On`; either key replaces the other
  non-`On` state. Multiple instruments can be soloed.
- If any instrument is soloed, only soloed instruments are audible. Otherwise,
  all instruments except explicitly muted ones are audible. Hydrogen export uses
  the same rule, omitting inaudible notes, not the template's instrument entries.
- Changes take effect for future playback events immediately, including while
  playing. They do not stop notes already sounding. Suppressed note-offs may
  therefore leave a note sounding until the synthesizer stops it; normal
  auto-stop behavior still applies to subsequent audible notes.
- Keyboard note preview is unaffected by mute and solo. Timing and song effects,
  including tempo effects in slots with inaudible notes, still apply.
- Opening and closing the list preserves the underlying editor mode, selection,
  focus, scroll positions, and playback state. `Space`, `Ctrl+s`, and `Ctrl+q`
  retain their existing behavior; input dialogs retain priority.
- Mute and solo are song edits: they mark the song dirty, are saved and loaded,
  and participate in undo/redo under the existing playback restrictions.

## Steps

1. **Add persistent instrument states and audibility rules.**
   - Add a serializable enum to instrument metadata, defaulting missing states
     to `On` for existing songs. Keep both `DirectMapped` and `CustomMapped`
     formats compatible, including the custom deserialization/validation path
     and its flattened metadata. Preserve strict rejection of invalid values
     and unknown fields. Initialize imported and newly created instruments to
     `On`; update affected constructors.
   - Provide shared indexed access and one audibility predicate for playback
     and export. Resolve audibility by Hyjack instrument index before custom
     pitch mapping, not by the mapped MIDI or Hydrogen target. Preserve existing
     behavior for notes referencing unconfigured direct-mapped indices when no
     solo is active; when a solo is active, they are inaudible. Preserve existing
     custom-mapping error behavior for notes that are otherwise audible.
   - Cover empty instrument lists and all representable instrument indices
     without truncation or index wraparound.
2. **Integrate edits with document history.**
   - Add a command and reversible event for changing an instrument's state,
     with index and before/after values. Use the existing atomic transaction,
     stale-value validation, dirty-state, history, redo-branching, and save
     mechanisms. No-op or invalid requests must not create history entries.
   - Make each toggle one undoable edit, end any active grouped slot edit when
     opening the list or editing an instrument, and keep the existing restriction
     on undo/redo during playback.
3. **Filter sequenced playback at dispatch time.**
   - Check the current audibility state when each scheduled note is dispatched,
     not when the timeline is built, so mute and solo changes affect pending,
     delayed, advanced, and looped notes without rebuilding the schedule.
     Consume and reschedule inaudible events normally.
   - Skip both note-on and note-off before instrument resolution and MIDI program
     selection, while leaving tempo processing and the separate preview path
     unchanged. Do not clear existing auto-stop tracking merely because an
     instrument becomes inaudible. Propagate actual MIDI errors as before.
4. **Filter Hydrogen export using the same rule.**
   - Omit inaudible notes before mapping, template lookup, auto-stop generation,
     and conflict checks. Keep row timing, tempo effects, pattern/sequence
     structure, and template instrument definitions unchanged.
   - Continue reporting mapping, target, and representability errors for audible
     notes, and preserve the existing failure-safe output behavior.
5. **Add the instrument-list view and controls.**
   - Open the list with `Ctrl+m` from the editor or while playing, after dialog
     handling. Show each instrument's index, name, and explicit state, with a
     clear selection and indication when solo makes an `On` instrument
     inaudible. Support `Up`/`Down`, `Home`/`End`, scrolling, empty lists, small
     terminals, `m`, `s`, and `Esc`.
   - Keep list visibility and selection as session-only UI state independent of
     playback mode. Ensure playback polling, position synchronization, start,
     stop, save, quit, and dialog handling continue while the list is visible;
     do not route list keystrokes to pattern editing.
   - Account for terminals that cannot distinguish `Ctrl+m` from `Enter`:
     preserve ordinary Enter behavior rather than accidentally opening the list,
     and document the enhanced-keyboard requirement where applicable.
6. **Document and verify.**
   - Keep `README.md` documentation very brief, focusing on the TUI controls.
     Document detailed audibility, preview, already-sounding notes, effects,
     persistence, export, and the JSON field and default in `operation.md`.
   - Add focused tests for legacy and new JSON in both mapping variants,
     invalid states, import defaults, edits, undo/redo, no-ops, dirty state, and
     save/load. Test all state transitions and combinations of multiple solos.
   - Test playback with recorded MIDI for normal, muted and soloed instruments,
     live toggles between deadlines, loops and seeks, note-offs, auto-stop,
     shared custom targets, invalid mappings, tempo effects, and unaffected
     preview. Test export parity, retained template instruments and effects,
     suppressed mapping/conflict errors, and errors for audible notes.
   - Test list rendering, scrolling and empty/small viewports; key routing and
     dialog priority; playback continuing while the list is open; restoration
     of the previous view; save/quit and history restrictions; and terminal
     keyboard compatibility.
   - Run `cargo build`, `cargo +nightly fmt`, `cargo clippy`, and `cargo test`;
     address warnings or errors caused by the changes.

## Status

- Step 1: complete. Instrument states are persistent, legacy instruments default
  to `On`, and shared indexed audibility rules are covered by tests. Validated
  with `cargo build`, `cargo +nightly fmt`, `cargo clippy`, and `cargo test`.
- Step 2: complete. Instrument state edits and toggles use reversible, atomic
  history transactions, end active slot-edit groups, and preserve no-op and
  invalid-request history. Validated with `cargo build`, `cargo +nightly fmt`,
  `cargo clippy`, and `cargo test`. Opening the list will end a slot-edit group
  when the list is introduced in step 5.
- Step 3: complete. Playback checks current audibility at note dispatch without
  changing scheduling, tempo effects, preview, or sounding-note tracking.
  Validated with `cargo build`, `cargo +nightly fmt`, `cargo clippy`, and
  `cargo test`.
- Step 4: complete. Hydrogen export filters inaudible notes before mapping and
  conflict checks, preserving timing, effects, and template instruments.
  Validated with `cargo build`, `cargo +nightly fmt`, `cargo clippy`, and
  `cargo test`.
- Step 5: complete. The session-only instrument list supports navigation, mute
  and solo, playback and global controls, dialog priority, and enhanced-keyboard
  compatibility. Validated with `cargo build`, `cargo +nightly fmt`,
  `cargo clippy`, and `cargo test`.
- Step 6: complete. Documented controls and operational behavior, verified the
  existing focused coverage, and added playback/export parity and dialog
  priority tests. Validated with `cargo build`, `cargo +nightly fmt`,
  `cargo clippy`, and `cargo test`. No steps remain.
