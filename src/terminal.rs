use std::io;
use std::io::{BufRead, Write};

use anyhow::Result;
use crossterm::cursor::Show;
use crossterm::event::{
  KeyboardEnhancementFlags, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use crossterm::execute;
use crossterm::terminal::{
  EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;

#[derive(Default)]
pub struct TerminalSession {
  restored: bool,
  keyboard_enhancement_enabled: bool,
}

fn prompt_confirmation(
  input: &mut impl BufRead,
  output: &mut impl Write,
  question: &str,
) -> Result<bool> {
  write!(output, "{question} [y/N] ")?;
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

impl TerminalSession {
  pub fn new() -> Self {
    Self {
      restored: false,
      keyboard_enhancement_enabled: false,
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
    self.restore(terminal)?;
    let prompt_result = prompt_confirmation(&mut io::stdin().lock(), &mut io::stdout(), question);
    // Resume even if input failed; report both errors if restoration also fails.
    let resume_result = self.resume(terminal, keyboard_enhancement_supported);
    match (prompt_result, resume_result) {
      (Ok(confirmed), Ok(())) => Ok(confirmed),
      (Err(error), Ok(())) | (Ok(_), Err(error)) => Err(error),
      (Err(input_error), Err(resume_error)) => Err(anyhow::anyhow!(
        "Confirmation failed: {input_error}; terminal restoration failed: {resume_error}"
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
        assert_eq!(output, format!("{question} [y/N] ").as_bytes());
      }
    }
  }

  #[test]
  fn confirmation_prompt_reports_end_of_input() {
    assert!(prompt_confirmation(&mut &b""[..], &mut Vec::new(), "Continue?").is_err());
  }
}
