# Hyjack

![](./images/screenshot.png)

([More screenshots](./doc/screenshots.md))

Hyjack is a program for creating and playing music. It runs in the terminal and is operated entirely using the keyboard.

The UI is inspired by traditional [music trackers](https://en.wikipedia.org/wiki/Music_tracker), although it is not really a tracker under the surface. Playback relies on an external software synthesizer controlled via MIDI.



## Installation

Start by [installing Rust and Cargo](https://doc.rust-lang.org/cargo/getting-started/installation.html), if you haven't already.

Then, clone the Hyjack repository and build the project:

```bash
git clone https://github.com/emilaxelsson/hyjack.git
cd hyjack
cargo install --path .
```

Check that the installation was successful by running:

```bash
ls $HOME/.cargo/bin/
```

The printed list should include the following binaries: `hydrogen-to-hyjack`, `hyjack`, `hyjack-to-hydrogen`.

Finally, add `$HOME/.cargo/bin/` to your `PATH` environment variable.



## A front end for Hydrogen

The motivation behind Hyjack is quite specific: to provide an efficient, keyboard-centric interface to the [Hydrogen drum machine](http://www.hydrogen-music.org/). I really like Hydrogen as an open-source, high-quality drum machine, but I prefer the editing experience of tracker programs.

My intended workflow is as follows:

  1. Edit drum (and bass) patterns in Hyjack.
  2. Enjoy live playback in Hydrogen via MIDI.
  3. When done, [convert the song to a Hydrogen song file](#converting-to-hydrogen) and render an audio file in Hydrogen.



## Hydrogen setup

This section explains how to set up Hydrogen for use with Hyjack.

Start by opening up Hydrogen's MIDI settings and check that a suitable input port is selected. The following settings have been tested to work well on Hydrogen 1.2.4 to 1.2.7 (Ubuntu 24.04).

![](./images/h2_midi_settings.png)

Note in particular:

  * **PROGRAM_CHANGE mapped to SELECT_INSTRUMENT:** This mapping is required so that Hyjack can select different instruments during playback.
  * **Unchecked "Ignore note-off":** See [Note-off](#note-off) about why this is useful for playback with Hyjack.

You also need to ensure that the Input Mode is set to "Instrument". This setting is found in the Options menu.

![](./images/h2_input_mode.png)

Next, create a new song and load a drum kit. Adjust mixer settings as needed.



## Terminal setup

Hyjack is entirely based on keyboard input, and strives to make editing as smooth and efficient as possible.
It uses some keyboard shortcuts that aren't available in traditional terminals, and full use of Hyjack requires a terminal that supports the [Kitty keyboard protocol](https://sw.kovidgoyal.net/kitty/keyboard-protocol/). The only such terminal that I have tried is [Kitty itself](https://sw.kovidgoyal.net/kitty/).

### Kitty setup

Kitty intercepts some shortcuts before Hyjack can see them. Disable these mappings when Hyjack is focused:

```
map --when-focus-on title:hyjack ctrl+shift+l no_op
map --when-focus-on title:hyjack ctrl+shift+v no_op
map --when-focus-on title:hyjack ctrl+y no_op
```

(As an aside, disabling `ctrl+shift+v` would be good even if there was no shortcut clash. It prevents accidentally pasting arbitrary clipboard text into Hyjack. Pasting text amounts to pressing the corresponding keys for each character, which can lead to unintended edits.)



## Example

Start Hydrogen and load the file [GMRockKit_template.h2song](./examples/GMRockKit_template.h2song). This is an empty song with the drum kit GMRockKit loaded.

Next, start Hyjack with the file [were_not_gonna_take_it.json](./examples/were_not_gonna_take_it.json):

```bash
hyjack examples/were_not_gonna_take_it.json
```

You should now see a prompt that looks something like this:

```
╭───────────────────────────────────────
│ ♫ MIDI output:
  0. Silent playback
  1. Midi Through:Midi Through Port-0 14:0
  2. Hydrogen:Hydrogen Midi-In 128:0
Choice: █
```

Select the Hydrogen MIDI input option.

The Hyjack UI starts up, and you can press `Space` to start playing.

### Converting to Hydrogen

After editing, you can convert the Hyjack song to a Hydrogen song. This is useful e.g. for rendering a final audio file.

The conversion makes use of a Hydrogen template song to preserve the drum kit and mixer settings. We can use the same template that we previously opened in Hydrogen for playback.

```bash
hyjack-to-hydrogen examples/Were_not_gonna_take_it.json \
 --template examples/GMRockKit_template.h2song --output converted.h2song
```

Open the resulting file in Hydrogen to play or render it. The template's instruments are matched by their order, as in MIDI playback, so use the same instrument ordering as in Hyjack. The converter keeps the template's kit and settings, but replaces its song title, tempo, patterns, sequence and timeline.



## Creating a new song

An easy way to start a new song with GMRockKit is to copy the template file and start Hyjack with it:

```bash
cp ./examples/GMRockKit_template.json my_song.json
hyjack my_song.json
```

[GMRockKit_template.json](./examples/GMRockKit_template.json) is an empty song configured for Hydrogen's GMRockKit drum kit.

You can also generate a new empty Hyjack song from any Hydrogen song:

```bash
hydrogen-to-hyjack examples/GMRockKit_template.h2song > my_song.json
hyjack my_song.json
```

This creates an empty Hyjack song file with song name, BPM and instruments from the Hydrogen song. The generated file has a single track. You may want add tracks by changing

```json
  "track_titles": [
    "Track 1"
  ],
```

to something like this:

```json
  "track_titles": [
    "Hat/ride",
    "Kick",
    "Snare",
    "Toms",
    "Cymbals"
  ],
```



## Keyboard controls

Some of the keyboard shortcuts (e.g. `Ctrl+Enter`) only work with the [Kitty keyboard control](https://blessed.readthedocs.io/en/latest/keyboard_kitty.html), which some traditional terminal emulators may not support.

### Universal

  * `Space` – Start/stop playback
  * `Ctrl+s` – Save the song to file
  * `Ctrl+q` – Quit the application
  * `Ctrl+m` – Open the instrument list; use `Up`/`Down` or `Home`/`End` to select, `m` to toggle mute, `s` to toggle solo, and `Esc` to close.

When playback is stopped and no input dialog is open:

  * `Ctrl+z` – Undo the last document edit
  * `Ctrl+y` – Redo the last undone edit
  * `Ctrl+Shift+z` – Show undo/redo history in the underlying terminal; press `Enter` to return

### Pattern panel

The two upper letter rows on the keyboard correspond to notes in the following way:

```
C  C# D  D# E  F  F# G  G# A  A# B  C  C# D  D#
——————————————————————————————————————————————
   w     e        t     y     u        o     p
a     s     d  f     g     h     j  k     l
```

Pressing one of these keys when the note column is focused will insert the corresponding note. Instrument number and velocity can be set using the digit keys.
The last four keys are in the next octave. Hold `Shift` to enter a note one octave higher, or `Alt+Shift` for one octave lower. These offsets combine and are limited to the supported octave range (0–8); they do not change the editor's octave setting.

When the effect column is focused:

  * `T` – Set the slot's tempo effect to `T00` (100 BPM).
  * `D` – Set the slot's delay effect to `D00`.
  * `E` – Set the slot's advance effect to `E00`.
  * `Delete` – Remove only the effect in the focused slot.
  * Use digit keys to edit the effect's value. 00–99 corresponds to:
      - 100–199 BPM for tempo
      - 0–99% of the row duration for delay and advance

Effects can be entered without a note. Tempo effects still apply; delay and advance have no playback effect until a note is added. Inserting or replacing a note preserves any existing effect.

Editing:

  * Hold `Shift` while using navigation keys to select an inclusive rectangle of rows and whole tracks in the current pattern.
  * `Esc` – Clear the selection.
  * `Ctrl+c` / `Ctrl+x` – Copy / cut the selection, or the whole slot under the cursor if nothing is selected.
  * `Ctrl+v` – Paste at the cursor, replacing destination slots, including with empty slots.
  * `Ctrl+Shift+v` – Mix-paste at the cursor, leaving destinations unchanged for empty source slots.
  * `Delete` – Remove selected notes, or remove only the effect if the effect column is focused. See [the deletion rules](./doc/operation.md#deletion-in-the-pattern-panel) for details.
  * `Ctrl+Delete` – Clear the selected slots including all effects.
  * `Enter` – Edit the focused column in the selected slots (or focused slot). Enters a mode with the following controls:
      - `Up`/`Down` – Increase/decrease each applicable value.
      - `PgUp`/`PgDown` – Increase/decrease value by a larger amount.
      - `Home`/`End` – Set each applicable value to its minimum/maximum.
      - `Enter`/`Esc` – Exit edit mode.
      - `Ctrl+Enter` – Copy the cursor note's attributes (octave, velocity and instrument) to the editor settings and exit edit mode.

For details, see:

  * [Copy, cut and paste](./doc/operation.md#copy-cut-and-paste-in-the-pattern-panel)
  * [Element-editing](./doc/operation.md#element-editing-in-the-pattern-panel)

Navigation:

  * `Up`/`Down`/`Left`/`Right` – Navigate to previous/next row/column in the pattern grid
  * `Ctrl+Up`/`Ctrl+Down`/`Ctrl+Left`/`Ctrl+Right` – Scroll pattern up/down/left/right
  * `Tab`/`Shift+Tab` – Navigate to the next/previous track in the same column, or the last/first column at the pattern boundary
  * `PgUp`/`PgDown` – Navigate to the first/last row of the current pattern, then previous/next pattern
  * `Home`/`End` – Navigate to the first/last column of the current pattern row
  * `Ctrl+Home`/`Ctrl+End` – Navigate to the first row of the song/last row of the song or pool
  * `F2` – Rename pattern
  * `F3` – Switch to sequence panel
  * `Ctrl+Ins` – Insert a new pattern using the song's pattern defaults
  * `z`/`x`/`c`/`v` – Switch focus to editor's octave/velocity/step/instrument setting

A segment of the song sequence can be marked as a *loop region*. This causes the player to loop within the defined region.

Loop region commands:

  * `Ctrl+L` – Set the loop region to the current sequence title, or extend the loop region downwards if the current title is already part of the region.
  * `Ctrl+Shift+L` – Clear the loop region

Moving focus to the sequence panel clears the loop region.

### Sequence panel

  * `Up`/`Down` – Navigate to previous/next pattern title
  * `PgUp`/`PgDown` – Navigate to the previous/next page in the sequence
  * `Home`/`End` – Navigate to the first/last title in the sequence
  * `Ctrl+Up`/`Ctrl+Down` – Move current title up/down in the sequence list
  * `D` – Duplicate current title in the sequence list
  * `Ctrl+D` – Duplicate pattern
  * `Ctrl+Ins` – Insert a new pattern using the song's pattern defaults
  * `Delete` – Remove current title (moves to pool if it is the only reference)
  * `Ctrl+Delete` – Delete the current pattern and all its song and pool references after confirmation; blocked if the song would become empty
  * `F2` – Rename pattern
  * `F4`/`Enter` – Switch to pattern panel

### Editor settings

  * `Up`/`Down` – Increase/decrease value of focused setting
  * `PgUp`/`PgDown` – Increase/decrease value by larger amount
  * `Left`/`Right` – Navigate to previous/next setting within the editor settings
  * `Home`/`End` – Set value to minimum/maximum
  * `z`/`x`/`c`/`v` – Navigate to octave/velocity/step/instrument setting
  * `Enter`/`Esc` – Exit editor settings

### Player

  * `Space` – Stop playback
  * `Home` – Restart playback
  * `PgUp`/`PgDown` – Go to the previous/next pattern of the song



## Clipboard

The copy/paste functionality in Hyjack (see [Pattern panel editing](#pattern-panel)) uses the system clipboard. It can be used to copy/paste content between different Hyjack instances (of matching version) as well.

See the [copy, cut and paste rules](./doc/operation.md#copy-cut-and-paste-in-the-pattern-panel) for details.



## Configuring instruments

The [hydrogen-to-hyjack](#hydrogen-to-hyjack) converter creates a song with direct-mapped instruments; for example:

```json
{
  "instruments": {
    "DirectMapped": [
      {
        "name": "Kick",
        "velocity_boundaries": []
      },
      {
        "name": "Stick",
        "velocity_boundaries": []
      },
      {
        "name": "Snare",
        "velocity_boundaries": []
      },
      ...
    ]
  }
}
```

`DirectMapped` means that the instruments are listed in the same order as they appear in the Hydrogen template. The listing is simply there to give each instrument a name in Hyjack.

The `velocity_boundaries` field is explained [below](#layered-velocity).

### Custom instrument mappings

In addition to direct-mapped instruments, Hyjack also support *custom-mapped instruments*. These allow you to configure instruments that map *different pitches* of a Hyjack instrument to *different target instruments* in Hydrogen. (Hydrogen itself does not support using different samples for different pitches, so Hyjack offers a way around this limitation.)

Note: Custom-mapped instruments must be configured manually. The TUI does not expose the mappings, and [hydrogen-to-hyjack](./creating-a-new-song) only generates direct-mapped instruments.

For pitch-dependent instrument selection, replace the song's `DirectMapped` section with `CustomMapped` in the JSON file.

Here is an example:

```json
{
  "instruments": {
    "CustomMapped": [
      {
        "name": "Snare",
        "velocity_boundaries": [],
        "auto_stop_note": false,
        "mappings": [
          { "target_instrument": 2, "output_start": 0 }
        ]
      },
      {
        "name": "Bass guitar",
        "velocity_boundaries": [],
        "auto_stop_note": true,
        "mappings": [
          { "input_max": 35, "target_instrument": 0, "output_start": 36 },
          { "input_min": 36, "input_max": 71, "target_instrument": 1, "output_start": 36 }
        ]
      }
    ]
  }
}
```

Explanation:

  * Array positions in the `CustomMapped` array are Hyjack instrument indices (just like for `DirectMapped` instruments).
  * Each mapping in the `mappings` array covers an input pitch interval from `input_min` to `input_max` (inclusive, and not larger than 0–107).
      - An omitted `input_min` defaults to 0; an omitted `input_max` defaults to 107.
      - The calculated output pitch is `output_start + input_pitch - input_min`, using the effective lower bound.
  * `target_instrument` is a zero-based MIDI program number and the position in the Hydrogen template's instrument list.

Intervals may appear in any order, but must not overlap or have gaps between them. Pitches outside the covered range may be left unmapped; an unlayered instrument may have no intervals.

In the above example, the "Snare" instrument maps pitches *unchanged*, while "Bass guitar" remaps its pitches according to the specified intervals. You typically don't use pitch mappings for percussion instruments.

Every custom-mapped instrument requires a Boolean `auto_stop_note` field. When true, playback and note preview stop that Hyjack instrument's previous sounding note before playing its next note. We cannot rely on Hydrogen's auto-stop note feature for this, because it only works within a single Hydrogen instrument.

Invalid mappings are rejected when loading the song. Playback and note preview skip unmapped pitches or missing custom instruments and show a warning banner. Hydrogen export treats unmapped pitches as errors.

### Layered velocity

Hyjack represents note velocity using a number from 0 to 99. This number is converted to the range 0-127 in the MIDI back end.

Hydrogen instruments use velocity layers to allow different sets of samples to be triggered depending on the velocity of the note. Additionally, each instrument has an "Apply velocity" toggle that determines whether the sample should be scaled down according to the note's velocity.

When "Apply velocity" is enabled, the instrument can be seen as supporting the full range of note velocities. Then it makes sense to use the full range 0-99 in Hyjack as well.

#### Layer blindness

However, when "Apply velocity" is disabled, the velocity range is effectively limited to the number of layers. Let's say we have an instrument with 4 layers (Hydrogen represents velocities as the range 0.0-1.0):

  * Layer 1: 0.0 - 0.2
  * Layer 2: 0.2 - 0.4
  * Layer 3: 0.4 - 0.8
  * Layer 4: 0.8 - 1.0

It is possible to still use the 0-99 range in Hyjack and let Hydrogen do the mapping. However, there are two problems with this approach:

  1. It is not obvious to the Hyjack user where the layer boundaries are. For example, the user may find that a note at velocity 70 is too loud and therefore change it to 50 to get a softer sound. However, this won't make any difference, because layer 3 stretches all the way from (roughly) 40 to 80.
  2. Velocities near the boundaries may suffer from rounding errors due to the conversion from range 0-99 (Hyjack), to 0-127 (MIDI), to 0.0-1.0 (Hydrogen). This could lead to a difference in sound between live playback and offline conversion to Hydrogen.

#### Velocity boundaries in Hyjack

To solve both problems, Hyjack can be configured to be aware of instrument layers. This is done using the `velocity_boundaries` field of each instrument. It can look as follows in Hyjack's JSON format:

```json
{
  "instruments": {
    "DirectMapped": [
      {
        "name": "Snare",
        "velocity_boundaries": [0.2, 0.4, 0.8]
      },
      ...
    ]
  }
}
```

(Velocity boundaries can also be set in `CustomMapped` instruments.)

The above specifies that the "Snare" instrument has velocity boundaries at 0.2, 0.4, and 0.8, which corresponds to the four layers in the earlier example.

To disable layer awareness for an instrument, simply use `velocity_boundaries: []`.

The `hydrogen-to-hyjack` utility (see [Creating a new song](#creating-a-new-song)) automatically populates the `velocity_boundaries` from the instruments in a Hydrogen song.

#### Snapped editing

When velocity boundaries are defined for an instrument, Hyjack tries to help you jump between layers and stay away from the boundaries (solving both problems mentioned above). In particular:

  * When inserting a new note, the editor's velocity will snap to the nearest layer midpoint. For example, if the editor is set to velocity 70, the above Snare instrument will snap it to the midpoint of layer 3, which is 60.
  * When adjusting the velocity of an existing note using up/down or page up/page down, the velocity will snap to the nearest layer midpoint as well.
  * Exact velocities can still be set manually using digits on the keyboard, but saving the song snaps layered notes to their nearest layer midpoint, including in the editor, even if writing the file fails. Velocity 0 remains unchanged because it represents note-off; other velocities remain nonzero.



## MIDI details

### Note-off

Hyjack sends note-off when playing a note with velocity 0. It first selects the note's instrument, so this can be used e.g. to choke a cymbal or to control the length of a bass note. Custom instruments with `auto_stop_note` enabled also send note-off before their next note, as described in [Custom instrument mappings](#custom-instrument-mappings).

When using Hydrogen as synthesizer, make sure its "Ignore Note-Off" setting is disabled. Otherwise it will ignore note-off messages from Hyjack.

For ordinary notes (i.e. velocity greater than 0), without custom auto-stop enabled, Hyjack does not send note-off messages. This is usually good for drums, because:

  * Drums typically have short decay times
  * Multiple sequential hits on the same drum should overlap naturally

Long-sustaining instruments such as a bass guitar are a different story. You usually don't want sequential bass notes to overlap (unless you're deliberately playing a chord or a legato passage). Hydrogen can handle this by setting "Auto-Stop Note" for such instruments. This means that the old note stops automatically when a new note is played, even if no note-off message is received.

With "Auto-Stop Note" enabled, simultaneous notes can only be achieved by playing them on different instruments. For example, you can have two bass instruments based on the same set of samples.



## Hydrogen conversion

As we saw in the [example](#example) above, Hyjack provides two utilities for converting from and to Hydrogen songs:

  * `hydrogen-to-hyjack` initializes a Hyjack song from a Hydrogen song.
  * `hyjack-to-hydrogen` converts a Hyjack song to a Hydrogen song.

### hydrogen-to-hyjack

Usage:

```bash
hydrogen-to-hyjack <hydrogen-song> > <hyjack-song>
```

This initializes an empty Hyjack song with the same song name, BPM and instruments as the Hydrogen song.

The main purpose of this conversion is to make the instruments match up between the two programs. In particular, it ensures that [velocity layers](#layered-velocity) are set correctly.

### hyjack-to-hydrogen

Usage:

```bash
hyjack-to-hydrogen <hyjack-song> --template <hydrogen-template> --output <hydrogen-song>
```

This converts the playable sequence to a Hydrogen song, with timing quantized to Hydrogen ticks. The flags `--template` and `--output` can be shortened to `-t` and `-o`, respectively.

Conveniently, the output file may be used as the template for subsequent conversions.

About the conversion:

  * The playable sequence is exported; patterns in the pool are not. The editor's loop region is ignored.
  * Tempo effects split patterns at the affected rows and become Hydrogen timeline markers.
  * Delay and advance effects are included, even across pattern and tempo boundaries.
  * Hydrogen positions use 48 ticks per beat, so timings and pattern lengths are rounded to the nearest tick; a tempo slice too short to represent is reported as an error.
  * Notes advanced before the start of the song are placed at the start, as in Hyjack playback.
  * Notes due at or beyond the end are placed at the last tick.
  * Velocity-zero notes become Hydrogen note-off events.
  * Custom instruments with `auto_stop_note` enabled have additional requirements for their Hydrogen targets. See [auto-stop in Hydrogen export](./doc/operation.md#auto-stop-in-hydrogen-export).
