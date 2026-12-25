use std::process::Stdio;
use std::time::Duration;

use anyhow::{ensure, Context, Result};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::time::timeout;

#[tokio::test]
async fn closing_the_parent_pipe_stops_the_helper() -> Result<()> {
    stop_helper(None).await
}

#[tokio::test]
#[ignore = "requires a local GGUF at SERVEMATE_TEST_TEXT_MODEL and native inference hardware"]
async fn closing_the_parent_pipe_with_a_loaded_text_model() -> Result<()> {
    let path =
        std::env::var_os("SERVEMATE_TEST_TEXT_MODEL").context("set SERVEMATE_TEST_TEXT_MODEL")?;
    stop_helper(Some(std::path::Path::new(&path))).await
}

async fn stop_helper(model: Option<&std::path::Path>) -> Result<()> {
    let home = tempfile::tempdir()?;
    if let Some(path) = model {
        let models = home.path().join("models");
        std::fs::create_dir(&models)?;
        std::fs::copy(path, models.join("s1-mini-minidictate-01-q4_k_m.gguf"))?;
    }

    let mut child = Command::new(env!("CARGO_BIN_EXE_servemate"))
        .arg("--home")
        .arg(home.path())
        .args([
            "serve",
            "--port",
            "0",
            "--stop-with-parent",
            "--app-managed",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let ready = timeout(Duration::from_secs(15), lines.next_line())
        .await??
        .context("helper ended before announcing its port")?;
    let port: u16 = ready
        .strip_prefix("port=")
        .context("missing port")?
        .parse()?;
    if model.is_some() {
        // A completed request leaves both the weights and the session on the worker.
        reqwest::Client::builder()
            .no_proxy()
            .build()?
            .post(format!("http://127.0.0.1:{port}/v1/completions"))
            .timeout(Duration::from_secs(60))
            .json(&serde_json::json!({"model":"minidictate_01","prompt":"Hello","max_tokens":1}))
            .send()
            .await?
            .error_for_status()?;
    }

    drop(child.stdin.take());
    let status = timeout(Duration::from_secs(5), child.wait()).await??;
    ensure!(status.success(), "helper exited with {status}");
    ensure!(
        !home.path().join("running.json").exists(),
        "stale running note"
    );
    Ok(())
}
