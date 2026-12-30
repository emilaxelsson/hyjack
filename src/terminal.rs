use std::io;
use std::io::{BufRead, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::Result;
use crossterm::cursor::Show;
use crossterm::event::{
  KeyboardEnhancementFlags, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use crossterm::execute;
use crossterm::terminal::{
  EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::backend::{Backend, CrosstermBackend};
use ratatui::layout::Position;
use ratatui::style::{Modifier, Style};
use ratatui::{Frame, Terminal};
use signal_hook::consts::SIGINT;

/// Draw a steady cursor as part of the frame, keeping the terminal cursor hidden.
///
/// This prevents flicker from cell updates and repeated cursor visibility changes.
/// The render callback returns the cursor position and must not set the frame's
/// hardware cursor. Positions outside the frame are not drawn.
pub(crate) fn draw_with_cursor<B: Backend>(
  terminal: &mut Terminal<B>,
  render: impl FnOnce(&mut Frame) -> Option<Position>,
) -> std::result::Result<(), B::Error> {
  terminal.hide_cursor()?;
  terminal.draw(|frame| {
    if let Some(position) = render(frame)
      && let Some(cell) = frame.buffer_mut().cell_mut(position)
    {
      cell.set_style(Style::new().add_modifier(Modifier::REVERSED));
    }
  })?;
  Ok(())
}

pub struct PromptInterrupts {
  default_action: Arc<AtomicBool>,
}

struct PromptInterruptGuard {
  default_action: Arc<AtomicBool>,
  previous: bool,
}

impl Drop for PromptInterruptGuard {
  fn drop(&mut self) {
    self.default_action.store(self.previous, Ordering::SeqCst);
  }
}

impl PromptInterrupts {
  /// Install the process-wide SIGINT handler once, before starting other threads.
  ///
  /// The handler retains its state for the lifetime of the process.
  pub fn new() -> Result<Self> {
    let default_action = Arc::new(AtomicBool::new(true));
    signal_hook::flag::register_conditional_default(SIGINT, Arc::clone(&default_action))?;
    Ok(Self { default_action })
  }

  fn guard(&self) -> PromptInterruptGuard {
    PromptInterruptGuard {
      default_action: Arc::clone(&self.default_action),
      previous: self.default_action.swap(false, Ordering::SeqCst),
    }
  }

  /// Ignore Ctrl+C while running a prompt, restoring the previous state on exit.
  ///
  /// Protected prompts must not overlap across threads.
  pub fn protect<T>(&self, prompt: impl FnOnce() -> T) -> T {
    let _guard = self.guard();
    prompt()
  }
}

pub struct TerminalSession {
  restored: bool,
  keyboard_enhancement_enabled: bool,
  interrupts: PromptInterrupts,
}

fn prompt_confirmation(
  input: &mut impl BufRead,
  output: &mut impl Write,
  question: &str,
) -> Result<bool> {
  writeln!(output, "╭───────────────────────────────────────")?;
  write!(output, "│ {question} [y/N] ")?;
  output.flush()?;
  let mut answer = String::new();
  if input.read_line(&mut answer)? == 0 {
    anyhow::bail!("Terminal input ended while awaiting confirmation");
  }
  Ok(matches!(
    answer.trim().to_ascii_lowercase().as_str(),
    "y" | "yes"
  ))
}

fn prompt_info(input: &mut impl BufRead, output: &mut impl Write, information: &str) -> Result<()> {
  writeln!(output, "{information}")?;
  write!(output, "Press Enter to continue...")?;
  output.flush()?;
  let mut answer = String::new();
  if input.read_line(&mut answer)? == 0 || !answer.ends_with('\n') {
    anyhow::bail!("Terminal input ended while awaiting Enter");
  }
  Ok(())
}

fn validate_choices(choices: &[&str], start: usize, default: Option<usize>) -> Result<usize> {
  let last_index = choices
    .len()
    .checked_sub(1)
    .ok_or_else(|| anyhow::anyhow!("A choice prompt requires at least one choice"))?;
  anyhow::ensure!(
    default.is_none_or(|index| index < choices.len()),
    "Invalid default choice"
  );
  start
    .checked_add(last_index)
    .ok_or_else(|| anyhow::anyhow!("Choice numbering overflows"))
}

/// Prompt in the normal terminal and return the selected zero-based choice index.
///
/// `start` controls the displayed numbering; `default`, if present, is a choice index.
pub(crate) fn prompt_choice(
  input: &mut impl BufRead,
  output: &mut impl Write,
  question: &str,
  choices: &[&str],
  start: usize,
  default: Option<usize>,
) -> Result<usize> {
  let last = validate_choices(choices, start, default)?;
  writeln!(output, "╭───────────────────────────────────────")?;
  writeln!(output, "│ {question}")?;
  for (index, choice) in choices.iter().enumerate() {
    let default_label = if Some(index) == default {
      " [default]"
    } else {
      ""
    };
    writeln!(output, "  {}. {choice}{default_label}", start + index)?;
  }

  loop {
    if let Some(default) = default {
      write!(output, "Choice [{}]: ", start + default)?;
    } else {
      write!(output, "Choice: ")?;
    }
    output.flush()?;
    let mut answer = String::new();
    if input.read_line(&mut answer)? == 0 {
      anyhow::bail!("Terminal input ended while awaiting a choice");
    }
    let answer = answer.trim();
    if let (true, Some(default)) = (answer.is_empty(), default) {
      return Ok(default);
    }
    if let Some(index) = answer
      .parse::<usize>()
      .ok()
      .and_then(|number| number.checked_sub(start))
      .filter(|&index| index < choices.len())
    {
      return Ok(index);
    }
    writeln!(output, "Enter a number from {start} to {last}.")?;
  }
}

impl TerminalSession {
  pub fn new(interrupts: PromptInterrupts) -> Self {
    Self {
      restored: false,
      keyboard_enhancement_enabled: false,
      interrupts,
    }
  }

  pub fn restore(&mut self, terminal: &mut Terminal<CrosstermBackend<io::Stdout>>) -> Result<()> {
    if self.keyboard_enhancement_enabled {
      execute!(terminal.backend_mut(), PopKeyboardEnhancementFlags)?;
      self.keyboard_enhancement_enabled = false;
    }
    disable_raw_mode()?;
    execute!(terminal.backend_mut(), LeaveAlternateScreen)?;
    terminal.show_cursor()?;
    self.restored = true;
    Ok(())
  }

  fn restore_fallback(&mut self) {
    if self.restored {
      return;
    }

    let mut stdout = io::stdout();
    if self.keyboard_enhancement_enabled {
      let _ = execute!(stdout, PopKeyboardEnhancementFlags);
      self.keyboard_enhancement_enabled = false;
    }
    let _ = disable_raw_mode();
    let _ = execute!(stdout, LeaveAlternateScreen, Show);
    self.restored = true;
  }

  /// Enter the alternate screen and enable supported keyboard enhancements.
  ///
  /// Records a successful keyboard enhancement push so restoration can pop it.
  /// Raw mode is managed separately by the caller.
  pub fn enter_alternate_screen(
    &mut self,
    output: &mut impl Write,
    keyboard_enhancement_supported: bool,
  ) -> Result<()> {
    execute!(output, EnterAlternateScreen)?;
    if keyboard_enhancement_supported {
      execute!(
        output,
        PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
      )?;
      self.keyboard_enhancement_enabled = true;
    }
    Ok(())
  }

  /// Return to the TUI after restoring the normal terminal for input.
  ///
  /// Re-enables raw mode and the alternate screen, then clears the terminal for
  /// a full redraw. Marks cleanup as needed before changing terminal state so
  /// the fallback can run if any step fails.
  fn resume(
    &mut self,
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    keyboard_enhancement_supported: bool,
  ) -> Result<()> {
    self.restored = false;
    enable_raw_mode()?;
    self.enter_alternate_screen(terminal.backend_mut(), keyboard_enhancement_supported)?;
    terminal.clear()?;
    Ok(())
  }

  /// Ask a yes/no question in the normal terminal, then resume the TUI.
  pub fn get_user_confirmation(
    &mut self,
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    keyboard_enhancement_supported: bool,
    question: &str,
  ) -> Result<bool> {
    self.prompt(terminal, keyboard_enhancement_supported, || {
      prompt_confirmation(&mut io::stdin().lock(), &mut io::stdout(), question)
    })
  }

  /// Show information in the normal terminal, then resume the TUI.
  pub fn show_info(
    &mut self,
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    keyboard_enhancement_supported: bool,
    information: &str,
  ) -> Result<()> {
    self.prompt(terminal, keyboard_enhancement_supported, || {
      prompt_info(&mut io::stdin().lock(), &mut io::stdout(), information)
    })
  }

  /// Ask the user to select a numbered choice in the normal terminal.
  pub fn get_user_choice(
    &mut self,
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    keyboard_enhancement_supported: bool,
    question: &str,
    choices: &[&str],
    start: usize,
    default: Option<usize>,
  ) -> Result<usize> {
    // Validate before leaving the TUI as well as when called without a session.
    validate_choices(choices, start, default)?;
    self.prompt(terminal, keyboard_enhancement_supported, || {
      prompt_choice(
        &mut io::stdin().lock(),
        &mut io::stdout(),
        question,
        choices,
        start,
        default,
      )
    })
  }

  fn prompt<T>(
    &mut self,
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    keyboard_enhancement_supported: bool,
    prompt: impl FnOnce() -> Result<T>,
  ) -> Result<T> {
    let _guard = self.interrupts.guard();
    self.restore(terminal)?;
    let prompt_result = prompt();
    // Resume even if input failed; report both errors if restoration also fails.
    let resume_result = self.resume(terminal, keyboard_enhancement_supported);
    match (prompt_result, resume_result) {
      (Ok(answer), Ok(())) => Ok(answer),
      (Err(error), Ok(())) | (Ok(_), Err(error)) => Err(error),
      (Err(input_error), Err(resume_error)) => Err(anyhow::anyhow!(
        "Prompt failed: {input_error}; terminal restoration failed: {resume_error}"
      )),
    }
  }
}

impl Drop for TerminalSession {
  fn drop(&mut self) {
    self.restore_fallback();
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn rendering_keeps_terminal_cursor_hidden_between_frames() {
    use std::cell::RefCell;
    use std::rc::Rc;

    use ratatui::layout::Rect;
    use ratatui::widgets::Paragraph;
    use ratatui::{TerminalOptions, Viewport};

    #[derive(Clone, Default)]
    struct Output(Rc<RefCell<Vec<u8>>>);
    impl Write for Output {
      fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.borrow_mut().extend_from_slice(bytes);
        Ok(bytes.len())
      }

      fn flush(&mut self) -> io::Result<()> {
        Ok(())
      }
    }

    let output = Output::default();
    let backend = CrosstermBackend::new(output.clone());
    let mut terminal = Terminal::with_options(
      backend,
      TerminalOptions {
        viewport: Viewport::Fixed(Rect::new(0, 0, 10, 4)),
      },
    )
    .unwrap();
    // Cover an unchanged cursor, a move, clipping, and a frame with no cursor.
    for (text, cursor) in [
      ("first", Some(Position::new(4, 2))),
      ("first", Some(Position::new(4, 2))),
      ("second", Some(Position::new(4, 1))),
      ("outside", Some(Position::new(10, 4))),
      ("hidden", None),
    ] {
      output.0.borrow_mut().clear();
      draw_with_cursor(&mut terminal, |frame| {
        frame.render_widget(Paragraph::new(text), frame.area());
        cursor
      })
      .unwrap();
      let output = output.0.borrow();
      let output = std::str::from_utf8(&output).unwrap();
      assert!(output.starts_with("\x1b[?25l"), "{output:?}");
      assert!(!output.contains("\x1b[?25h"), "{output:?}");
    }
  }

  #[cfg(unix)]
  const PROMPT_SIGINT_CHILD: &str = "HYJACK_TEST_PROMPT_SIGINT";

  #[cfg(unix)]
  fn run_prompt_sigint_child() -> ! {
    use std::time::Duration;

    let interrupts = PromptInterrupts::new().unwrap();
    let interrupted = Arc::new(AtomicBool::new(false));
    signal_hook::flag::register(SIGINT, Arc::clone(&interrupted)).unwrap();
    // Let the parent know the signal was handled before it supplies an answer.
    let observer = std::thread::spawn(move || {
      while !interrupted.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_millis(10));
      }
      println!("Interrupt observed");
    });
    let choice = interrupts.protect(|| {
      prompt_choice(
        &mut io::stdin().lock(),
        &mut io::stdout(),
        "Choose:",
        &["First"],
        1,
        None,
      )
      .unwrap()
    });
    observer.join().unwrap();
    assert_eq!(choice, 0);
    println!("Prompt completed");
    io::stdout().flush().unwrap();
    signal_hook::low_level::raise(SIGINT).unwrap();
    panic!("SIGINT should terminate the process outside a prompt");
  }

  #[cfg(unix)]
  fn read_until_suffix(output: &mut impl io::Read, received: &mut Vec<u8>, suffix: &[u8]) {
    while !received.ends_with(suffix) {
      let mut byte = [0];
      assert_eq!(output.read(&mut byte).unwrap(), 1);
      received.push(byte[0]);
    }
  }

  #[cfg(unix)]
  #[test]
  fn ctrl_c_is_caught_only_during_prompts() {
    use std::io::Read;
    use std::os::unix::process::ExitStatusExt;
    use std::process::{Command, Stdio};

    // Signal handlers are process-wide, so exercise them in a separate process.
    if std::env::var_os(PROMPT_SIGINT_CHILD).is_some() {
      run_prompt_sigint_child();
    }

    let mut child = Command::new(std::env::current_exe().unwrap())
      .args([
        "--exact",
        "terminal::tests::ctrl_c_is_caught_only_during_prompts",
        "--nocapture",
      ])
      .env(PROMPT_SIGINT_CHILD, "1")
      .stdin(Stdio::piped())
      .stdout(Stdio::piped())
      .spawn()
      .unwrap();
    let mut output = child.stdout.take().unwrap();
    let mut received = Vec::new();
    read_until_suffix(&mut output, &mut received, b"Choice: ");
    assert!(
      Command::new("kill")
        .args(["-INT", &child.id().to_string()])
        .status()
        .unwrap()
        .success()
    );
    read_until_suffix(&mut output, &mut received, b"Interrupt observed\n");
    let mut input = child.stdin.take().unwrap();
    input.write_all(b"1\n").unwrap();
    drop(input);
    output.read_to_end(&mut received).unwrap();
    assert!(String::from_utf8_lossy(&received).contains("Prompt completed"));
    assert_eq!(child.wait().unwrap().signal(), Some(SIGINT));
  }

  #[test]
  fn confirmation_prompt_requires_explicit_confirmation() {
    for question in ["Continue?", "Unsaved changes.\nQuit?"] {
      for (answer, expected) in [
        ("y\n", true),
        (" YES \n", true),
        ("\n", false),
        ("no\n", false),
        ("anything\n", false),
      ] {
        let mut output = Vec::new();
        assert_eq!(
          prompt_confirmation(&mut answer.as_bytes(), &mut output, question).unwrap(),
          expected
        );
        assert_eq!(
          output,
          format!("╭───────────────────────────────────────\n│ {question} [y/N] ").as_bytes()
        );
      }
    }
  }

  #[test]
  fn confirmation_prompt_reports_end_of_input() {
    assert!(prompt_confirmation(&mut &b""[..], &mut Vec::new(), "Continue?").is_err());
  }

  #[test]
  fn information_prompt_displays_message_and_waits_for_enter() {
    let mut output = Vec::new();
    prompt_info(&mut &b"\n"[..], &mut output, "History").unwrap();
    assert_eq!(output, b"History\nPress Enter to continue...");
  }

  #[test]
  fn information_prompt_rejects_eof_before_enter() {
    assert!(prompt_info(&mut &b""[..], &mut Vec::new(), "History").is_err());
    assert!(prompt_info(&mut &b"text"[..], &mut Vec::new(), "History").is_err());
  }

  #[test]
  fn information_prompt_propagates_io_errors() {
    struct FailingIo;
    impl io::Read for FailingIo {
      fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        Err(io::Error::other("input"))
      }
    }
    impl io::Write for FailingIo {
      fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        Err(io::Error::other("output"))
      }
      fn flush(&mut self) -> io::Result<()> {
        Err(io::Error::other("output"))
      }
    }
    assert!(
      prompt_info(
        &mut io::BufReader::new(FailingIo),
        &mut Vec::new(),
        "History"
      )
      .is_err()
    );
    assert!(prompt_info(&mut &b"\n"[..], &mut FailingIo, "History").is_err());
  }

  #[test]
  fn choice_prompt_selects_default_or_number() {
    let choices = ["Save to song.json", "Don't save", "Cancel"];
    for (answer, expected) in [("\n", 0), ("1\n", 0), (" 2 \n", 1), ("3\n", 2)] {
      let mut output = Vec::new();
      assert_eq!(
        prompt_choice(
          &mut answer.as_bytes(),
          &mut output,
          "Unsaved changes:",
          &choices,
          1,
          Some(0)
        )
        .unwrap(),
        expected
      );
      assert_eq!(
        String::from_utf8(output).unwrap(),
        "╭───────────────────────────────────────\n│ Unsaved changes:\n  1. Save to song.json [default]\n  2. Don't save\n  3. Cancel\nChoice [1]: "
      );
    }

    assert_eq!(
      prompt_choice(
        &mut &b"\n"[..],
        &mut Vec::new(),
        "Choose:",
        &choices,
        1,
        Some(2)
      )
      .unwrap(),
      2
    );
  }

  #[test]
  fn choice_prompt_supports_custom_numbering_without_a_default() {
    let choices = ["Silent playback", "MIDI port"];
    let mut output = Vec::new();
    assert_eq!(
      prompt_choice(
        &mut &b"\n2\n0\n"[..],
        &mut output,
        "MIDI output:",
        &choices,
        0,
        None,
      )
      .unwrap(),
      0
    );
    assert_eq!(
      String::from_utf8(output).unwrap(),
      "╭───────────────────────────────────────\n│ MIDI output:\n  0. Silent playback\n  1. MIDI port\nChoice: Enter a number from 0 to 1.\nChoice: Enter a number from 0 to 1.\nChoice: "
    );
    assert_eq!(
      prompt_choice(
        &mut &b"8\n"[..],
        &mut Vec::new(),
        "Choose:",
        &choices,
        7,
        None
      )
      .unwrap(),
      1
    );
    assert_eq!(
      prompt_choice(
        &mut &b"\n"[..],
        &mut Vec::new(),
        "Choose:",
        &choices,
        7,
        Some(1)
      )
      .unwrap(),
      1
    );
  }

  #[test]
  fn choice_prompt_retries_invalid_input() {
    let mut output = Vec::new();
    let choices = ["First", "Second"];
    assert_eq!(
      prompt_choice(
        &mut &b"0\n3\nno\n2\n"[..],
        &mut output,
        "Choose:",
        &choices,
        1,
        Some(0),
      )
      .unwrap(),
      1
    );
    assert_eq!(
      String::from_utf8(output)
        .unwrap()
        .matches("Enter a number from 1 to 2.")
        .count(),
      3
    );
  }

  #[test]
  fn choice_prompt_reports_end_of_input() {
    let choices = ["First", "Second"];
    assert!(prompt_choice(&mut &b""[..], &mut Vec::new(), "Choose:", &choices, 1, None).is_err());
  }

  #[test]
  fn choice_prompt_rejects_invalid_configuration() {
    let choices = ["First", "Second"];
    assert!(
      prompt_choice(
        &mut &b"\n"[..],
        &mut Vec::new(),
        "Choose:",
        &choices,
        1,
        Some(2)
      )
      .is_err()
    );
    assert!(prompt_choice(&mut &b""[..], &mut Vec::new(), "Choose:", &[], 0, None).is_err());
    assert!(
      prompt_choice(
        &mut &b""[..],
        &mut Vec::new(),
        "Choose:",
        &choices,
        usize::MAX,
        None
      )
      .is_err()
    );
  }
}
