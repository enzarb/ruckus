use std::sync::Arc;

use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

use crate::adapter::AcpAgentAdapter;

/// Run an ACP JSON-RPC 2.0 agent over standard input/output (newline-delimited JSON).
pub async fn serve_stdio(adapter: Arc<AcpAgentAdapter>) -> std::io::Result<()> {
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Value>();

    let writer_handle = tokio::spawn(async move {
        let mut stdout = tokio::io::stdout();
        while let Some(msg) = out_rx.recv().await {
            if let Ok(mut line) = serde_json::to_string(&msg) {
                line.push('\n');
                if stdout.write_all(line.as_bytes()).await.is_err() {
                    break;
                }
                let _ = stdout.flush().await;
            }
        }
    });

    let stdin = tokio::io::stdin();
    let mut lines = BufReader::new(stdin).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        match serde_json::from_str::<Value>(trimmed) {
            Ok(val) => {
                adapter.handle_message(val, out_tx.clone()).await;
            }
            Err(e) => {
                let err = crate::protocol::AcpResponse::err(
                    Value::Null,
                    -32700,
                    format!("Invalid JSON: {e}"),
                );
                let _ = out_tx.send(serde_json::to_value(err).unwrap());
            }
        }
    }

    drop(out_tx);
    let _ = writer_handle.await;
    Ok(())
}
