# Complex instruments

## Task

Allow instruments to map different pitches to different target MIDI instruments. The mapping should be completely hidden from the Hyjack TUI user.

  * Extend the `Instruments` enum with `CustomMapped`, so that direct-mapped instruments are still supported.
  * Custom-mapped instruments may have velocity layers, but an instrument with velocity
    layers must have exactly one mapping interval. Instruments without layers may have
    multiple intervals, and both kinds may coexist in the same song.
  * Custom-mapped instruments have to be configured manually in JSON. No support from Hyjack.
  * `hyjack-to-hydogen` should support custom-mapped instruments by mapping to the corresponding Hydrogen instruments.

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
     or overlapping ranges, invalid target programs, and ranges whose translated output
     exceeds the MIDI pitch range. Report an error when a played or exported custom-mapped
     note has no matching range. Keep existing direct-mapped handling of unknown indices
     unchanged.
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
   - Document the manual JSON format, inclusive and open-ended range semantics,
     transposition, velocity-layer restriction, error behavior, and identity mapping in
     the README.
   - Add focused tests for JSON round trips and invalid ranges, boundaries and gaps,
     translated pitches and identity ranges, mixed layered and unlayered custom instruments,
     rejection of layered instruments without exactly one interval, velocity editing,
     unchanged direct mapping, playback and preview including note-off and program caching,
     and Hydrogen export including missing targets and failure-safe output.
   - Run `cargo build`, `cargo +nightly fmt`, `cargo clippy`, and `cargo test`.
