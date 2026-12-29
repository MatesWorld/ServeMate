//! A sign-in that a provider's own program makes, as T3 Code runs them: the
//! program shows a sign-in page, the user signs in there in any browser,
//! and the page then shows a code, which the server passes to the program.
//! The program keeps the sign-in itself. Claude Code's `claude auth login`
//! and Antigravity's `agy acp --login` sign in so.

use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{ChildStdin, Command};
use tokio::sync::{oneshot, watch};

use super::{Problem, TextError};

/// How long the program may take to show its sign-in page.
const PAGE_TIMEOUT: Duration = Duration::from_secs(30);
/// How long it may take to finish once it has the code: within the 30
/// seconds the app waits for a reply.
const CODE_TIMEOUT: Duration = Duration::from_secs(20);
/// How long the user has to bring back the code.
const WINDOW: Duration = Duration::from_secs(600);

/// A sign-in that waits for its code. Dropped, its program stops.
pub struct Waiting {
    stdin: ChildStdin,
    ended: watch::Receiver<Option<bool>>,
    // Stops the program when dropped.
    _stop: oneshot::Sender<()>,
}

/// How a sign-in ended: `None` while it runs, then whether it signed in.
pub type Ended = watch::Receiver<Option<bool>>;

/// Starts `command`, the program's sign-in, and returns the first line of
/// its output that `is_page` takes for its sign-in page. A sign-in that
/// gets no code within ten minutes stops.
pub async fn start(
    mut command: Command,
    name: &str,
    is_page: impl Fn(&str) -> bool,
) -> Result<(String, Waiting), TextError> {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                TextError::new(
                    Problem::NotInstalled,
                    format!("{name} is not installed on this computer"),
                )
            } else {
                TextError::upstream(format!("{name} sign-in could not start: {error}"))
            }
        })?;
    let stdin = child.stdin.take().expect("stdin is piped");
    let stdout = child.stdout.take().expect("stdout is piped");
    let mut lines = BufReader::new(stdout).lines();
    let shown = tokio::time::timeout(PAGE_TIMEOUT, async {
        while let Ok(Some(line)) = lines.next_line().await {
            let line = line.trim();
            if is_page(line) {
                return Some(line.to_string());
            }
        }
        None
    })
    .await;
    let page = shown
        .ok()
        .flatten()
        .ok_or_else(|| TextError::upstream(format!("{name} did not show a sign-in page")))?;
    // Read to its end, so the program never waits on a full pipe.
    tokio::spawn(async move { while let Ok(Some(_)) = lines.next_line().await {} });
    let (ended_sender, ended) = watch::channel(None);
    let (stop, stopped) = oneshot::channel::<()>();
    tokio::spawn(async move {
        let signed_in = tokio::select! {
            status = child.wait() => status.is_ok_and(|status| status.success()),
            // Dropped, or the user took too long.
            _ = stopped => false,
            () = tokio::time::sleep(WINDOW) => false,
        };
        let _ = child.start_kill();
        let _ = ended_sender.send(Some(signed_in));
    });
    Ok((
        page,
        Waiting {
            stdin,
            ended,
            _stop: stop,
        },
    ))
}

impl Waiting {
    /// How the sign-in ends. A program may also finish without a code: when
    /// the browser was on this computer, it can come back to the program.
    pub fn ended(&self) -> Ended {
        self.ended.clone()
    }

    /// Gives the program `code` and waits for it to finish.
    pub async fn finish(mut self, code: &str, name: &str) -> Result<(), TextError> {
        if self.ended.borrow().is_some() {
            return Err(TextError::upstream(format!(
                "{name} sign-in has ended; start again"
            )));
        }
        let sent = async {
            self.stdin.write_all(format!("{code}\n").as_bytes()).await?;
            self.stdin.flush().await
        };
        if let Err(error) = sent.await {
            return Err(TextError::upstream(format!(
                "{name} sign-in stopped: {error}"
            )));
        }
        let ended =
            tokio::time::timeout(CODE_TIMEOUT, self.ended.wait_for(|ended| ended.is_some())).await;
        match ended {
            Ok(Ok(ended)) if *ended == Some(true) => Ok(()),
            Ok(_) => Err(TextError::upstream(format!(
                "{name} could not finish the sign-in; start again"
            ))),
            Err(_) => Err(TextError::new(
                Problem::Timeout,
                format!("{name} did not finish the sign-in in time"),
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A program that shows a page, reads one line, and succeeds when it
    /// is `good`.
    fn program() -> Command {
        #[cfg(windows)]
        let mut command = Command::new("cmd.exe");
        #[cfg(windows)]
        command.args(["/d", "/v:on", "/c"]).raw_arg(
            r#"echo starting&echo https://example.com/sign-in&set /p code=&if "!code!"=="good" (exit /b 0) else (exit /b 1)"#,
        );
        #[cfg(not(windows))]
        let mut command = Command::new("/bin/sh");
        #[cfg(not(windows))]
        command.args([
            "-c",
            "echo starting; echo https://example.com/sign-in; read code; [ \"$code\" = good ]",
        ]);
        command
    }

    #[tokio::test]
    async fn the_code_finishes_the_sign_in() {
        let is_page = |line: &str| line.starts_with("https://");
        let (page, waiting) = start(program(), "Test", is_page).await.unwrap();
        assert_eq!(page, "https://example.com/sign-in");
        let ended = waiting.ended();
        waiting.finish("good", "Test").await.unwrap();
        assert_eq!(*ended.borrow(), Some(true));

        let (_, waiting) = start(program(), "Test", is_page).await.unwrap();
        let ended = waiting.ended();
        assert!(waiting.finish("bad", "Test").await.is_err());
        assert_eq!(*ended.borrow(), Some(false));
    }
}
