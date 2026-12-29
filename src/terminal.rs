use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, Once};
use std::thread::ThreadId;
use std::time::Duration;

use crossterm::cursor::Show;
use crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    Event, KeyEventKind, MouseEventKind,
};
use crossterm::execute;
use crossterm::terminal::{
    BeginSynchronizedUpdate, EndSynchronizedUpdate, EnterAlternateScreen, LeaveAlternateScreen,
    disable_raw_mode, enable_raw_mode,
};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;

use crate::app::App;
use crate::{terminal_palette, ui};

const EVENT_POLL: Duration = Duration::from_millis(50);
const PALETTE_PROBE_TIMEOUT: Duration = Duration::from_millis(100);

static PANIC_HOOK_INSTALLED: Once = Once::new();
static SESSION_ACTIVE: AtomicBool = AtomicBool::new(false);
static SESSION_MOUSE: AtomicBool = AtomicBool::new(false);
static SESSION_THREAD: Mutex<Option<ThreadId>> = Mutex::new(None);

pub fn run(app: &mut App, capture_mouse: bool) -> io::Result<()> {
    let mut session = TerminalSession::enter(capture_mouse)?;
    let result = run_loop(&mut session.terminal, app, capture_mouse);
    app.shutdown();
    result
}

fn run_loop(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    app: &mut App,
    capture_mouse: bool,
) -> io::Result<()> {
    let mut needs_redraw = true;
    while !app.should_quit() {
        if app.poll_tasks() {
            needs_redraw = true;
        }
        if needs_redraw {
            draw_frame(terminal, app)?;
            needs_redraw = false;
        }

        let timeout = app.next_poll_timeout(EVENT_POLL);
        if !event::poll(timeout)? {
            continue;
        }
        match event::read()? {
            Event::Key(key) if accepts_key_kind(key.kind) => {
                app.handle_key(key);
                needs_redraw = true;
            }
            Event::Mouse(mouse) if capture_mouse => match mouse.kind {
                MouseEventKind::ScrollDown => {
                    app.scroll_mouse(3);
                    needs_redraw = true;
                }
                MouseEventKind::ScrollUp => {
                    app.scroll_mouse(-3);
                    needs_redraw = true;
                }
                _ => {}
            },
            Event::Resize(..) => {
                needs_redraw = true;
            }
            Event::Paste(text) => {
                if app.handle_paste(&text) {
                    needs_redraw = true;
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn draw_frame(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    app: &mut App,
) -> io::Result<()> {
    execute!(terminal.backend_mut(), BeginSynchronizedUpdate)?;
    let draw_result = terminal.draw(|frame| ui::render(frame, app)).map(|_| ());
    let end_result = execute!(terminal.backend_mut(), EndSynchronizedUpdate);
    draw_result?;
    end_result
}

fn accepts_key_kind(kind: KeyEventKind) -> bool {
    matches!(kind, KeyEventKind::Press | KeyEventKind::Repeat)
}

fn is_session_thread(current: ThreadId) -> bool {
    SESSION_THREAD
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .is_some_and(|session_thread| session_thread == current)
}

fn set_session_thread(thread: Option<ThreadId>) {
    *SESSION_THREAD.lock().unwrap_or_else(|error| error.into_inner()) = thread;
}

fn install_panic_hook() {
    PANIC_HOOK_INSTALLED.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if is_session_thread(std::thread::current().id())
                && SESSION_ACTIVE.swap(false, Ordering::SeqCst)
            {
                set_session_thread(None);
                restore_terminal(&mut io::stdout(), SESSION_MOUSE.load(Ordering::SeqCst));
            }
            previous(info);
        }));
    });
}

fn restore_terminal(writer: &mut impl io::Write, capture_mouse: bool) {
    if capture_mouse {
        let _ = execute!(
            writer,
            DisableMouseCapture,
            DisableBracketedPaste,
            LeaveAlternateScreen,
            Show
        );
    } else {
        let _ = execute!(writer, DisableBracketedPaste, LeaveAlternateScreen, Show);
    }
    let _ = disable_raw_mode();
}

struct TerminalSession {
    terminal: Terminal<CrosstermBackend<io::Stdout>>,
    capture_mouse: bool,
}

impl TerminalSession {
    fn enter(capture_mouse: bool) -> io::Result<Self> {
        install_panic_hook();
        enable_raw_mode()?;
        terminal_palette::set_default_colors(terminal_palette::detect_default_colors(
            PALETTE_PROBE_TIMEOUT,
        ));
        let mut stdout = io::stdout();
        let enter_result = if capture_mouse {
            execute!(stdout, EnterAlternateScreen, EnableMouseCapture, EnableBracketedPaste)
        } else {
            execute!(stdout, EnterAlternateScreen, EnableBracketedPaste)
        };
        if let Err(error) = enter_result {
            restore_terminal(&mut stdout, capture_mouse);
            return Err(error);
        }
        SESSION_MOUSE.store(capture_mouse, Ordering::SeqCst);
        set_session_thread(Some(std::thread::current().id()));
        SESSION_ACTIVE.store(true, Ordering::SeqCst);

        match Terminal::new(CrosstermBackend::new(stdout)) {
            Ok(mut terminal) => {
                if let Err(error) = terminal.clear() {
                    SESSION_ACTIVE.store(false, Ordering::SeqCst);
                    set_session_thread(None);
                    restore_terminal(terminal.backend_mut(), capture_mouse);
                    return Err(error);
                }
                Ok(Self { terminal, capture_mouse })
            }
            Err(error) => {
                SESSION_ACTIVE.store(false, Ordering::SeqCst);
                set_session_thread(None);
                restore_terminal(&mut io::stdout(), capture_mouse);
                Err(error)
            }
        }
    }
}

impl Drop for TerminalSession {
    fn drop(&mut self) {
        if SESSION_ACTIVE.swap(false, Ordering::SeqCst) {
            set_session_thread(None);
            restore_terminal(self.terminal.backend_mut(), self.capture_mouse);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_press_and_repeat_but_not_release() {
        assert!(accepts_key_kind(KeyEventKind::Press));
        assert!(accepts_key_kind(KeyEventKind::Repeat));
        assert!(!accepts_key_kind(KeyEventKind::Release));
    }

    #[test]
    fn panic_restore_is_scoped_to_the_session_thread() {
        set_session_thread(Some(std::thread::current().id()));
        assert!(is_session_thread(std::thread::current().id()));
        let worker_matches =
            std::thread::spawn(|| is_session_thread(std::thread::current().id())).join().unwrap();
        set_session_thread(None);
        assert!(!worker_matches);
    }
}
