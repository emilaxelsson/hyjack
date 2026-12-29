# Complex instruments

## Task

Allow instruments to map different pitches to different target MIDI instruments. The mapping should be completely hidden from the Hyjack TUI user.

  * Extend the `Instruments` enum with `CustomMapped`, so that direct-mapped instruments are still supported.
  * Custom-mapped instruments may have velocity layers, but an instrument with velocity
    layers must have exactly one mapping interval. Instruments without layers may have
    multiple intervals, and both kinds may coexist in the same song.
  * Custom-mapped instruments have to be configured manually in JSON. No support from Hyjack.
  * `hyjack-to-hydogen` should support custom-mapped instruments by mapping to the corresponding Hydrogen instruments.

## Auto-stop note

Custom-mapped instruments should support an `auto_stop_note` flag which means that Hyjack
will stop the previous note for that instrument before playing the next one. Hydrogen's
auto-stop does not work for this, because it only operates within one Hydrogen instrument.
Auto-stopping is needed both for playback and export.

Direct-mapped instruments and custom instruments with auto-stop disabled must retain their
existing behavior.

### Auto-stop behavior in Hydrogen export

Note-off events in a Hydrogen song release all sounding notes on the instrument in
question. Hydrogen's song queue does not guarantee the order of simultaneous note-offs and
note-ons, so an explicit note-off at the same tick as a retrigger on the same instrument
can stop the new note. The exporter currently rejects this case.

How to avoid this limitation:

  * For same-instrument retriggers, rely on Hydrogen's instrument auto-stop, which stops
    the previous note before playing the new one.
  * For different targets, emit a note-off for the previous note's resolved Hydrogen
    instrument and pitch.

As an alternative approach, note lengths were considered instead of note-off (for the
exporter, not for playback), but Hydrogen clips custom note lengths at pattern boundaries,
so they cannot generally represent stops across patterns.

Only rely on Hydrogen auto-stop when the template enables it, interpreting its
`isStopNote` setting as Hydrogen does. Do not silently change the template: report
an actionable error without replacing the output if auto-stop is unavailable.
Because Hydrogen auto-stop affects every note on its target, shared targets can
change the behavior of another Hyjack instrument, including one with auto-stop
disabled. Report such conflicts and other unrepresentable cases, including ambiguous
simultaneous events, rather than silently exporting incorrect behavior.



## Plan

1. **Define the JSON representation and resolution rules.**
   - Preserve the existing `DirectMapped` format and behavior. Add a mutually exclusive
     `CustomMapped` variant containing an ordered list of named Hyjack instruments, each
     with pitch-range mappings and velocity boundaries. Empty boundaries mean full
     velocity resolution; nonempty boundaries require exactly one mapping interval.
   - Represent each mapping with inclusive input MIDI-pitch bounds, a zero-based target
     instrument number (as used by direct mapping), and an output pitch corresponding to
     the lower input bound. Preserve intervals within the range. Omitted lower and upper
     bounds mean the lowest and highest pitches supported by the editor, respectively.
     For example, an unbounded range with output start 0 is an identity mapping.
   - Reject layered instruments with anything other than one mapping interval, reversed
     or overlapping ranges, gaps between ranges, invalid target programs, and ranges
     whose translated output exceeds the MIDI pitch range. Allow pitches outside the
     covered range to remain unmapped, and report an error when a played or exported
     custom-mapped note has no matching range. Keep existing direct-mapped handling of
     unknown indices unchanged.
2. **Implement shared instrument resolution.**
   - Add a resolver in `src/state/instruments.rs` that converts a Hyjack instrument and
     input pitch to a target program and output pitch. Validate custom configuration on
     deserialization, including all JSON-loading paths, with actionable errors.
   - Extend name lookup and maximum-index handling for custom instruments; reuse existing
     velocity snapping and adjustment for layered instruments and full-resolution behavior
     for the others. Do not expose mapping configuration in the TUI.
3. **Apply the mapping during playback and note preview.**
   - Use the resolver for both sequenced playback and editor audition, for note-on and
     note-off alike. Cache the resolved target program, preserve timing and velocity, and
     propagate mapping errors through existing error handling.
4. **Update Hydrogen export.**
   - Resolve each note with the same mapping as playback; use the resolved target program
     as the position in the template's instrument list and emit the resolved pitch.
     Report missing mappings or template instruments with pattern and row context, without
     replacing the output on failure. Leave Hydrogen import direct-mapped.
5. **Document and verify.**
   - Document the manual JSON format, inclusive and open-ended range semantics, contiguous
     intervals, transposition, velocity-layer restriction, error behavior, and identity
     mapping in the README.
   - Add focused tests for JSON round trips, invalid ranges, boundaries, rejected internal
     gaps and allowed uncovered outer pitches,
     translated pitches and identity ranges, mixed layered and unlayered custom instruments,
     rejection of layered instruments without exactly one interval, velocity editing,
     unchanged direct mapping, playback and preview including note-off and program caching,
     and Hydrogen export including missing targets and failure-safe output.
   - Run `cargo build`, `cargo +nightly fmt`, `cargo clippy`, and `cargo test`.
6. **Add the custom-instrument auto-stop flag.**
   - Add a required Boolean `auto_stop_note` to each custom-mapped instrument;
     leave direct-mapped instruments unchanged.
7. **Stop the previous note during playback and preview.**
   - For an enabled instrument, track its previous sounding note and send its
     note-off before each new note, including preview notes. Use the previous
     note's resolved target program and pitch, even when the new note maps to a
     different Hydrogen instrument. Keep tracking independent per Hyjack
     instrument and account for explicit note-offs and playback lifecycle changes.
   - Hydrogen's auto-stop note feature only works within a single instrument. If
     Hyjack does not stop the previous note, it will keep sounding unless the new
     note happens to map to the same Hydrogen instrument as the previous one.
8. **Document and verify auto-stop.**
   - Document the flag and its playback and preview behavior in the
     README's custom mapping documentation. Explain that Hydrogen's auto-stop
     only works within a single Hydrogen instrument: without Hyjack stopping the
     previous note, it keeps sounding unless the new note maps to that same
     Hydrogen instrument.
   - Add focused tests for required JSON fields and round trips, enabled and
     disabled instruments, different and identical mapped targets, independent
     instruments, explicit note-offs, playback lifecycle changes, and preview.
     Verify the previous note-off precedes the new note-on.
   - Run `cargo build`, `cargo +nightly fmt`, `cargo clippy`, and `cargo test`.
9. **Preserve auto-stop in Hydrogen export.**
   - Implement per-instrument tracking and explicit note-offs for auto-stop, with
     failure-safe reporting of unrepresentable cases.
   - Add focused export tests for enabled and disabled auto-stop, same and different
     mapped targets, independent instruments, explicit note-offs, event ordering and
     timing, and transitions between and repeated uses of patterns. Update the
     documentation as needed and run `cargo build`, `cargo +nightly fmt`,
     `cargo clippy`, and `cargo test`.
10. **In export, use Hydrogen auto-stop for same-instrument retriggers.**
    - This step changes the note-off handling used in the preceding step.
    - Implement the same-instrument strategy and safeguards described in
      [Auto-stop note](#auto-stop-note), while retaining cross-instrument note-offs.
    - Add focused tests for same-target retriggers, enabled and disabled template
      settings, shared targets, different-target stops, simultaneous notes, explicit
      note-offs, pattern boundaries, and repeated patterns. Update the README and run
      `cargo build`, `cargo +nightly fmt`, `cargo clippy`, and `cargo test`.

**Later change:** Playback and note preview now skip notes with missing mappings or
custom instruments and show a warning banner instead of failing. Hydrogen export
still fails on these errors. The `play_note` helper extraction does not change behavior.



## JSON representation and resolution rules

The existing externally tagged `DirectMapped` representation remains unchanged.
`CustomMapped` is the alternative tag and contains an array whose positions are Hyjack
instrument indices:

```json
{
  "instruments": {
    "CustomMapped": [
      {
        "name": "Drum kit",
        "velocity_boundaries": [],
        "auto_stop_note": false,
        "mappings": [
          { "input_max": 35, "target_instrument": 0, "output_start": 36 },
          { "input_min": 36, "input_max": 71, "target_instrument": 1, "output_start": 36 }
        ]
      },
      {
        "name": "Layered instrument",
        "velocity_boundaries": [0.2, 0.4, 0.8],
        "auto_stop_note": false,
        "mappings": [
          { "target_instrument": 2, "output_start": 0 }
        ]
      }
    ]
  }
}
```

Each mapping requires integer `target_instrument` and `output_start` fields in the
MIDI range 0-127. The optional inclusive integer `input_min` and `input_max` bounds
must be in the editor's range 0-107; omitted or null bounds default to 0 and 107,
respectively. The translated pitch is `output_start + input_pitch - input_min`,
where `input_min` is the effective lower bound. Thus an unbounded interval with
`output_start: 0` is an identity mapping. A mapping is invalid if its effective
lower bound exceeds its upper bound, or if its translated upper pitch exceeds 127.

Mappings within an instrument may be listed in any order. When ordered by input pitch,
their inclusive ranges must not overlap, and each range after the first must start
exactly one pitch above the previous range's upper bound. Pitches below the first range
or above the last range may remain unmapped; an unlayered instrument may even have an
empty mapping list. A note outside the covered range, or referring to an absent custom
instrument, must produce an error during playback, preview, or export. Otherwise the
matching mapping supplies the zero-based MIDI program and translated pitch. Export uses
that program as the template instrument's list position. The existing direct-mapped
behavior, including unknown indices, remains unchanged.

`name` and `velocity_boundaries` have the same meanings as for `DirectMapped`.
Each custom instrument requires a Boolean `auto_stop_note`.
Custom velocity boundaries must be strictly increasing numbers between 0.0 and 1.0.
Empty boundaries select full velocity resolution; nonempty boundaries select the
existing layered velocity behavior and require exactly one mapping interval.
Validate custom configuration on every deserialization path and report actionable
errors. Neither the mappings nor their configuration are exposed in the TUI.

## Status

- Step 1: Complete — JSON representation and resolution rules defined above.
- Step 2: Complete — implemented validated custom instrument mappings and shared resolution,
  including metadata lookup and velocity handling. Build, formatting, Clippy, and tests passed.
- Step 3: Complete — applied shared resolution to playback and note preview, including
  note-off messages, resolved-program caching, and mapping errors. Build, formatting,
  Clippy, and tests passed.
- Step 4: Complete — Hydrogen export resolves mapped programs and pitches, reports
  missing mappings or template instruments with pattern and row context, and preserves
  output on failure. Build, formatting, Clippy, and tests passed.
- Step 5: Complete — documented custom mappings and verified the existing coverage,
  adding an editor-level test for mixed velocity behavior. Build, formatting, Clippy,
  and tests passed.
- Step 6: Complete — added the required custom-instrument auto-stop flag and JSON
  validation and round-trip tests. Build, formatting, Clippy, and tests passed.
- Step 7: Complete — stop previous notes during playback and preview, retaining
  per-instrument tracking across seeks and stop/start transitions and handling
  explicit note-offs. Build, formatting, Clippy, and tests passed.
- Step 8: Complete — documented auto-stop playback and preview behavior and verified
  enabled and disabled instruments, JSON validation and round trips, mapped targets,
  explicit note-offs, lifecycle changes, and preview. Build, formatting, Clippy,
  and tests passed.
- Step 9: Complete — export auto-stop note-offs across pattern occurrences, reject
  Hydrogen ordering and note-isolation limitations, and preserve output on failure.
  Build, formatting, Clippy, and tests passed.
- Step 10: Complete — use template-enabled Hydrogen auto-stop for same-target
  retriggers, preserve cross-target note-offs, and reject shared-target and timing
  conflicts. Build, formatting, Clippy, and tests passed.

No steps remain.
