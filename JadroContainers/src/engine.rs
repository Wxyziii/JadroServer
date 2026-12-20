//! The rootless Docker Engine: its HTTP API for data, the CLI where a process is attached.

use http_body_util::{BodyExt, Full};
use hyper::{Method, Request, body::Bytes, body::Incoming};
use hyper_util::rt::TokioIo;
use jadro_link::{Fault, Reply, Session};
use serde_json::{Value, json};
use std::{process::Stdio, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
    process::{Child, Command},
};

/// Docker 25 and later speak this; pinning it keeps the answers' format from changing.
pub const API: &str = "/v1.44";
const ANSWER_LIMIT: usize = 16 * 1024 * 1024;

#[derive(Clone)]
pub struct Engine {
    pub socket: String,
}

pub fn encode(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

impl Engine {
    /// Streams an answer. Errors carry the Engine's own explanation.
    pub async fn open(&self, method: Method, path: &str, body: Option<&Value>) -> Reply<Incoming> {
        let unreachable = |_| Fault::new(503, "Docker doesn't answer on this machine");
        let stream = UnixStream::connect(&self.socket)
            .await
            .map_err(unreachable)?;
        let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
            .await
            .map_err(|_| Fault::new(503, "Docker doesn't answer on this machine"))?;
        tokio::spawn(connection);
        let data = body.map(Value::to_string).unwrap_or_default();
        let request = Request::builder()
            .method(method)
            .uri(format!("{API}{path}"))
            .header("Host", "docker")
            .header("Content-Type", "application/json")
            .body(Full::new(Bytes::from(data)))
            .map_err(|_| Fault::internal())?;
        let response = sender
            .send_request(request)
            .await
            .map_err(|_| Fault::new(502, "Docker closed the connection"))?;
        let status = response.status();
        let body = response.into_body();
        if status.is_success() || status.as_u16() == 304 {
            return Ok(body);
        }
        let text = collect(body).await.unwrap_or_default();
        let message = serde_json::from_slice::<Value>(&text)
            .ok()
            .and_then(|v| v["message"].as_str().map(str::to_owned))
            .unwrap_or_else(|| "Docker refused the request".into());
        Err(Fault::new(
            match status.as_u16() {
                404 => 404,
                409 => 409,
                400..=499 => 422,
                // The Engine answers 500 for things like a port that is taken.
                _ => 409,
            },
            message,
        ))
    }

    pub async fn call(&self, method: Method, path: &str, body: Option<&Value>) -> Reply<Value> {
        let body = self.open(method, path, body).await?;
        let data = collect(body).await?;
        if data.is_empty() {
            return Ok(Value::Null);
        }
        Ok(serde_json::from_slice(&data).unwrap_or(Value::Null))
    }
    pub async fn get(&self, path: &str) -> Reply<Value> {
        tokio::time::timeout(Duration::from_secs(45), self.call(Method::GET, path, None))
            .await
            .map_err(|_| Fault::new(504, "Docker took too long to answer"))?
    }
    pub async fn post(&self, path: &str, body: Option<&Value>) -> Reply<Value> {
        self.call(Method::POST, path, body).await
    }
    pub async fn delete(&self, path: &str) -> Reply<Value> {
        self.call(Method::DELETE, path, None).await
    }

    /// Pulls an image, reporting layers as they finish.
    pub async fn pull(&self, reference: &str, progress: Option<&Session>) -> Reply<()> {
        // The API treats a digest as part of the name; only a missing tag needs a default.
        let last = reference.rsplit('/').next().unwrap_or(reference);
        let reference = if last.contains(':') || last.contains('@') {
            reference.to_owned()
        } else {
            format!("{reference}:latest")
        };
        let path = format!("/images/create?fromImage={}", encode(&reference));
        let mut body = self.open(Method::POST, &path, None).await?;
        let mut lines = Lines::default();
        let mut layers = std::collections::BTreeMap::<String, (bool, u64)>::new();
        let mut reported = tokio::time::Instant::now();
        while let Some(frame) = body.frame().await {
            let Ok(data) = frame
                .map_err(|_| Fault::new(502, "The download was interrupted"))?
                .into_data()
            else {
                continue;
            };
            for line in lines.push(&data) {
                let Ok(event) = serde_json::from_slice::<Value>(&line) else {
                    continue;
                };
                if let Some(error) = event["error"].as_str() {
                    return Err(Fault::new(422, error));
                }
                let (Some(id), Some(status)) = (event["id"].as_str(), event["status"].as_str())
                else {
                    continue;
                };
                if !status.starts_with("Pulling from") {
                    let layer = layers.entry(id.to_owned()).or_default();
                    layer.0 |= matches!(status, "Pull complete" | "Already exists");
                    if status == "Downloading" {
                        layer.1 = event["progressDetail"]["current"].as_u64().unwrap_or(0);
                    }
                }
            }
            if let Some(session) = progress
                && reported.elapsed() > Duration::from_millis(500)
            {
                reported = tokio::time::Instant::now();
                session
                    .event(&json!({"layers_done":layers.values().filter(|l| l.0).count(),
                        "layers_total":layers.len(),"bytes":layers.values().map(|l| l.1).sum::<u64>()}))
                    .await?;
            }
        }
        Ok(())
    }

    /// A Docker CLI process with no environment, so nothing of the Agent's reaches it.
    pub fn cli(&self, arguments: &[&str]) -> Command {
        let mut command = Command::new("/usr/bin/docker");
        command
            .env_clear()
            .args(["--host", &format!("unix://{}", self.socket)])
            .args(arguments)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        command
    }

    /// Runs a command to its end and returns its output.
    pub async fn run(
        &self,
        arguments: &[&str],
        input: Option<&[u8]>,
        limit: usize,
        patience: Duration,
    ) -> Reply<Vec<u8>> {
        let mut command = self.cli(arguments);
        if input.is_some() {
            command.stdin(Stdio::piped());
        }
        let mut child = command.spawn().map_err(|_| no_cli())?;
        let work = async {
            let stdin = child.stdin.take();
            let write = async {
                if let (Some(mut stdin), Some(input)) = (stdin, input) {
                    let _ = stdin.write_all(input).await;
                }
            };
            let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
            let (_, output, error) = tokio::join!(
                write,
                bounded(stdout, limit + 1),
                bounded(stderr, 64 * 1024)
            );
            finish(&mut child, &error).await?;
            if output.len() > limit {
                return Err(Fault::new(413, "The output is too large"));
            }
            Ok(output)
        };
        tokio::time::timeout(patience, work)
            .await
            .map_err(|_| Fault::new(504, "Docker took too long"))?
    }
}

pub fn no_cli() -> Fault {
    Fault::new(
        503,
        "The Docker command line isn't installed on this machine",
    )
}

async fn bounded(source: Option<impl AsyncRead + Unpin>, limit: usize) -> Vec<u8> {
    let mut data = Vec::new();
    if let Some(source) = source {
        let mut source = source.take(limit as u64);
        let _ = source.read_to_end(&mut data).await;
        // Drain the rest so the process can end.
        let _ = tokio::io::copy(&mut source.into_inner(), &mut tokio::io::sink()).await;
    }
    data
}

/// Waits for the end. Scripts use exit codes 44 to 47 for what a person can act on.
pub async fn finish(child: &mut Child, error: &[u8]) -> Reply<()> {
    let status = child.wait().await.map_err(|_| Fault::internal())?;
    match status.code() {
        Some(0) => Ok(()),
        Some(44) => Err(Fault::missing()),
        Some(45) => Err(Fault::invalid("The file arrived damaged")),
        Some(46) => Err(Fault::conflict("Something with this name exists")),
        Some(47) => Err(Fault::new(507, "The machine's disk is full")),
        _ => {
            let text = String::from_utf8_lossy(error);
            let line = text
                .lines()
                .rev()
                .find(|line| !line.trim().is_empty())
                .unwrap_or("Docker couldn't do this");
            Err(Fault::conflict(
                line.trim_start_matches("Error response from daemon: "),
            ))
        }
    }
}

pub async fn collect(mut body: Incoming) -> Reply<Vec<u8>> {
    let mut data = Vec::new();
    while let Some(frame) = body.frame().await {
        if let Ok(chunk) = frame
            .map_err(|_| Fault::new(502, "Docker closed the connection"))?
            .into_data()
        {
            if data.len() + chunk.len() > ANSWER_LIMIT {
                return Err(Fault::new(502, "Docker's answer is too large"));
            }
            data.extend_from_slice(&chunk);
        }
    }
    Ok(data)
}

/// Splits a byte stream into lines, dropping lines that never end.
#[derive(Default)]
pub struct Lines(Vec<u8>);

impl Lines {
    pub fn push(&mut self, data: &[u8]) -> Vec<Vec<u8>> {
        self.0.extend_from_slice(data);
        let mut out = Vec::new();
        while let Some(end) = self.0.iter().position(|b| *b == b'\n') {
            let mut line: Vec<u8> = self.0.drain(..=end).collect();
            line.pop();
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            out.push(line);
        }
        if self.0.len() > 64 * 1024 {
            out.push(std::mem::take(&mut self.0));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_survive_any_split_and_stay_bounded() {
        let mut lines = Lines::default();
        assert!(lines.push(b"one\r\ntw").len() == 1);
        assert_eq!(lines.push(b"o\n\n"), vec![b"two".to_vec(), b"".to_vec()]);
        assert_eq!(lines.push(&[b'x'; 70_000])[0].len(), 70_000);
        assert_eq!(encode("a/b:1?x"), "a%2Fb%3A1%3Fx");
    }
}
