use std::any::Any;
use std::panic::{self, AssertUnwindSafe};
use std::path::PathBuf;
use std::{env, io};

use anyhow::Result;
use crossterm::cursor::Show;
use crossterm::execute;
use crossterm::terminal::{
  LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
  supports_keyboard_enhancement,
};
use hyjack::app::run_app;
use hyjack::player::select_midi_sink;
use hyjack::terminal::TerminalSession;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;

fn install_panic_hook() {
  let previous_hook = panic::take_hook();

  panic::set_hook(Box::new(move |panic_info| {
    let _ = disable_raw_mode();
    let mut stdout = io::stdout();
    let _ = execute!(stdout, LeaveAlternateScreen, Show);
    previous_hook(panic_info);
  }));
}

fn panic_payload_to_string(payload: &(dyn Any + Send)) -> String {
  if let Some(message) = payload.downcast_ref::<&str>() {
    (*message).to_string()
  } else if let Some(message) = payload.downcast_ref::<String>() {
    message.clone()
  } else {
    "unknown panic payload".to_string()
  }
}

fn main() -> Result<()> {
  let mut args = env::args_os();
  let program_name = args
    .next()
    .and_then(|name| name.into_string().ok())
    .unwrap_or_else(|| "hyjack".to_string());
  let song_file_path = match args.next() {
    Some(path) => PathBuf::from(path),
    None => {
      anyhow::bail!("usage: {program_name} <song-file-path>");
    }
  };

  if args.next().is_some() {
    anyhow::bail!("usage: {program_name} <song-file-path>");
  }

  let mut midi = select_midi_sink()?;
  install_panic_hook();
  enable_raw_mode()?;
  let mut session = TerminalSession::new();
  let keyboard_enhancement_supported = match supports_keyboard_enhancement() {
    Ok(true) => true,
    Ok(false) => {
      eprintln!(
        "Warning: terminal does not support enhanced keyboard input; some shortcuts may not work"
      );
      false
    }
    Err(error) => {
      eprintln!("Warning: could not detect terminal keyboard enhancement support: {error}");
      false
    }
  };
  let mut stdout = io::stdout();
  session.enter_alternate_screen(&mut stdout, keyboard_enhancement_supported)?;
  let backend = CrosstermBackend::new(stdout);
  let mut terminal = Terminal::new(backend)?;

  let result = match panic::catch_unwind(AssertUnwindSafe(|| {
    run_app(
      &mut terminal,
      &song_file_path,
      midi.as_mut(),
      |terminal, title, references| {
        let question = format!(
          "Delete pattern {title:?} and all {references} sequence reference(s)? This cannot be undone.\nDelete?"
        );
        session.get_user_confirmation(terminal, keyboard_enhancement_supported, &question)
      },
    )
  })) {
    Ok(result) => result,
    Err(payload) => Err(anyhow::anyhow!(
      "application panicked: {}",
      panic_payload_to_string(payload.as_ref())
    )),
  };

  // `restore` has better error handling than `restore_fallback` which is called in `Drop`
  session.restore(&mut terminal)?;

  result
}
