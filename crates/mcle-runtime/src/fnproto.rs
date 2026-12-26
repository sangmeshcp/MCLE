//! The Fn container contract: the function serves HTTP/1.1 on a Unix socket it creates, and
//! each invocation is a `POST /call` (fnproject/docs, `fn/develop/fn-format.md`).

use crate::process::{lock, read_body, read_headers, read_line, Job, Shared};
use bytes::Bytes;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::{mpsc, Mutex};

pub const SOCKET: &str = "lsnr.sock";

pub(crate) async fn serve(dir: PathBuf, jobs: Arc<Mutex<mpsc::Receiver<Job>>>, sh: Arc<Shared>) {
    let path = dir.join(SOCKET);
    while std::fs::metadata(&path).is_err() {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    sh.ready.notify_one();
    let mut jobs = jobs.lock().await;
    while let Some(job) = jobs.recv().await {
        let answer = call(&dir, &path, &job).await;
        let _ = job.reply.send(match answer {
            Ok((200, body)) => Ok(body),
            Ok((status, body)) => Err(error(status, &body)),
            Err(e) => {
                lock(&sh.logs).push_str(&format!("{e}\n"));
                Err(error(502, e.as_bytes()))
            }
        });
    }
}

fn error(status: u16, body: &[u8]) -> Bytes {
    let kind = if status == 504 {
        "FunctionTimeout"
    } else {
        "FunctionError"
    };
    let message = String::from_utf8_lossy(body);
    Bytes::from(serde_json::json!({"errorType": kind, "errorMessage": message}).to_string())
}

async fn call(dir: &Path, path: &Path, job: &Job) -> Result<(u16, Bytes), String> {
    let io = |e: std::io::Error| format!("cannot call the function: {e}");
    // The container writes this directory: a link out of it must not lead MCLE to another
    // socket of the machine.
    let real = std::fs::canonicalize(path).map_err(io)?;
    if !real.starts_with(std::fs::canonicalize(dir).map_err(io)?) {
        return Err("the function's socket is a link out of its directory".into());
    }
    let mut conn = BufReader::new(UnixStream::connect(&real).await.map_err(io)?);
    let deadline = OffsetDateTime::from_unix_timestamp_nanos(job.deadline_ms as i128 * 1_000_000)
        .ok()
        .and_then(|t| t.format(&Rfc3339).ok())
        .unwrap_or_default();
    let content_type: String = job
        .content_type
        .as_deref()
        .unwrap_or("application/json")
        .chars()
        .filter(|c| !c.is_control())
        .collect();
    let head = format!(
        "POST /call HTTP/1.1\r\nHost: localhost\r\nFn-Call-Id: {}\r\nFn-Deadline: {deadline}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        job.id,
        job.payload.len()
    );
    conn.write_all(head.as_bytes()).await.map_err(io)?;
    conn.write_all(&job.payload).await.map_err(io)?;
    let closed = || "the function closed the connection without an answer".to_string();
    let status = read_line(&mut conn)
        .await
        .and_then(|l| l.split_whitespace().nth(1)?.parse::<u16>().ok())
        .ok_or_else(closed)?;
    let headers = read_headers(&mut conn).await.ok_or_else(closed)?;
    let body = read_body(&mut conn, &headers).await.ok_or_else(closed)?;
    Ok((status, Bytes::from(body)))
}
