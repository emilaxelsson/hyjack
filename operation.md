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
  * `Delete` in another column removes the note and [note effects](#effect-categories),
  but preserves [song effects](#effect-categories). An effect-only slot is unchanged.
  * `Ctrl+Delete` clears the entire slot, including any effect.

With an active selection:

  * `Delete` removes all notes and [note effects](#effect-categories), including
    in effect-only slots. [Song effects](#effect-categories) are preserved.
  * `Ctrl+Delete` clears every selected slot, including any effects.
