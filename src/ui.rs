//! Line-based terminal interface.
//!
//! The editor blocks, so it runs on its own thread. The application asks it
//! for one line at a time, which leaves the terminal free for private prompts.

use std::io::{IsTerminal, Write};
use std::sync::{Arc, Mutex, mpsc};

use rustyline::completion::Completer;
use rustyline::error::ReadlineError;
use rustyline::highlight::Highlighter;
use rustyline::hint::Hinter;
use rustyline::history::MemHistory;
use rustyline::validate::Validator;
use rustyline::{Config, Context, Editor, ExternalPrinter, Helper};
use tokio::sync::oneshot;

use crate::auth::Secret;
use crate::commands::{Hints, complete};

type Printer = Box<dyn ExternalPrinter + Send>;

/// Prints without disturbing the line being typed.
#[derive(Clone, Default)]
pub struct Output(Arc<Mutex<Option<Printer>>>);

impl Output {
    pub fn line(&self, text: &str) {
        let mut printer = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let done = printer.as_mut().is_some_and(|p| p.print(format!("{text}\n")).is_ok());
        if !done {
            // Not println!: that would panic when stdout is a closed pipe.
            let _ = writeln!(std::io::stdout(), "{text}");
        }
    }
}

pub enum Input {
    Line(String),
    /// Ctrl-C.
    Interrupted,
    /// Ctrl-D, or the end of piped input.
    Closed,
}

enum Ask {
    Line { prompt: String, reply: oneshot::Sender<Input> },
    Secret { prompt: String, reply: oneshot::Sender<Option<Secret>> },
}

pub struct Ui {
    asks: mpsc::Sender<Ask>,
    pub hints: Arc<Mutex<Hints>>,
}

struct TabCompletion(Arc<Mutex<Hints>>);

impl Helper for TabCompletion {}
impl Highlighter for TabCompletion {}
impl Validator for TabCompletion {}
impl Hinter for TabCompletion {
    type Hint = String;
}

impl Completer for TabCompletion {
    type Candidate = String;
    fn complete(&self, line: &str, pos: usize, _: &Context<'_>) -> rustyline::Result<(usize, Vec<String>)> {
        let hints = self.0.lock().unwrap_or_else(|e| e.into_inner());
        Ok(complete(&line[..pos], &hints))
    }
}

impl Ui {
    pub fn start(output: &Output) -> anyhow::Result<Self> {
        let hints = Arc::new(Mutex::new(Hints::default()));
        // History stays in memory: a secret pasted by mistake must not reach the disk.
        let config = Config::builder().max_history_size(200)?.auto_add_history(true).build();
        let mut editor: Editor<TabCompletion, MemHistory> =
            Editor::with_history(config.clone(), MemHistory::with_config(&config))?;
        editor.set_helper(Some(TabCompletion(hints.clone())));
        if std::io::stdin().is_terminal()
            && std::io::stdout().is_terminal()
            && let Ok(printer) = editor.create_external_printer()
        {
            *output.0.lock().unwrap_or_else(|e| e.into_inner()) = Some(Box::new(printer));
        }
        let (asks, inbox) = mpsc::channel();
        std::thread::Builder::new().name("terminal".into()).spawn(move || {
            while let Ok(ask) = inbox.recv() {
                match ask {
                    Ask::Line { prompt, reply } => {
                        let _ = reply.send(match editor.readline(&prompt) {
                            Ok(line) => Input::Line(line),
                            Err(ReadlineError::Interrupted) => Input::Interrupted,
                            Err(_) => Input::Closed,
                        });
                    }
                    Ask::Secret { prompt, reply } => {
                        let _ = reply.send(read_secret(&prompt));
                    }
                }
            }
        })?;
        Ok(Self { asks, hints })
    }

    pub async fn line(&self, prompt: String) -> Input {
        let (reply, answer) = oneshot::channel();
        let _ = self.asks.send(Ask::Line { prompt, reply });
        answer.await.unwrap_or(Input::Closed)
    }

    /// Reads without echo. `None` if cancelled or left empty.
    pub async fn secret(&self, prompt: &str) -> Option<Secret> {
        let (reply, answer) = oneshot::channel();
        let _ = self.asks.send(Ask::Secret { prompt: prompt.into(), reply });
        answer.await.ok().flatten()
    }
}

fn read_secret(prompt: &str) -> Option<Secret> {
    let text = if std::io::stdin().is_terminal() {
        rpassword::prompt_password(prompt).ok()?
    } else {
        let mut line = String::new();
        std::io::stdin().read_line(&mut line).ok()?;
        line
    };
    let secret = Secret::new(text.trim());
    zeroize::Zeroize::zeroize(&mut { text });
    (!secret.is_empty()).then_some(secret)
}
