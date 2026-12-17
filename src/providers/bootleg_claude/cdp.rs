// Created by Mia (deepseek/deepseek-v4.1-flash-1214) — minimal Chrome DevTools
// Protocol client and Chrome launcher for the BootlegClaude provider.

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use log::{debug, warn};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::sleep;

use crate::config::AppConfig;

const DEFAULT_DEBUG_PORT: u16 = 9223;
pub const CLAUDE_NEW_URL: &str = "https://claude.ai/new";

/// Port used for the BootlegClaude Chrome DevTools endpoint.
pub fn debug_port() -> u16 {
    std::env::var("BOOTLEG_CLAUDE_CDP_PORT")
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(DEFAULT_DEBUG_PORT)
}

/// Directory holding BootlegClaude's state (Chrome profile, prompt file).
pub fn prompt_dir() -> PathBuf {
    AppConfig::tree().mia_dir.join("bootleg_claude")
}

/// Dedicated Chrome profile for BootlegClaude (keeps the claude.ai login).
pub fn profile_dir() -> PathBuf {
    prompt_dir().join("chrome-profile")
}

/// Find a Chrome/Chromium binary to drive.
pub fn find_chrome() -> Option<PathBuf> {
    if let Ok(raw) = std::env::var("BOOTLEG_CLAUDE_CHROME") {
        let path = PathBuf::from(shellexpand::tilde(&raw).to_string());
        if path.is_file() {
            return Some(path);
        }
        warn!(
            "BOOTLEG_CLAUDE_CHROME points to a missing file: {}",
            path.display()
        );
    }

    for name in [
        "google-chrome",
        "google-chrome-stable",
        "chromium",
        "chromium-browser",
        "chrome",
    ] {
        if let Ok(path) = which::which(name) {
            return Some(path);
        }
    }

    let absolute_candidates = [
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        "/Applications/Chromium.app/Contents/MacOS/Chromium",
        "C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe",
        "C:\\Program Files (x86)\\Google\\Chrome\\Application\\chrome.exe",
    ];
    absolute_candidates
        .iter()
        .map(PathBuf::from)
        .find(|p| p.is_file())
}

/// HTTP client for the local DevTools endpoints. Never proxies localhost.
pub fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .expect("failed to build the DevTools HTTP client")
}

async fn devtools_alive(client: &reqwest::Client, port: u16) -> bool {
    let url = format!("http://127.0.0.1:{port}/json/version");
    matches!(
        tokio::time::timeout(Duration::from_secs(2), client.get(url).send()).await,
        Ok(Ok(resp)) if resp.status().is_success()
    )
}

/// Make sure a Chrome instance with remote debugging on `port` is running.
/// Launches Chrome with the dedicated BootlegClaude profile if needed.
pub async fn ensure_chrome(client: &reqwest::Client, port: u16) -> Result<()> {
    if devtools_alive(client, port).await {
        return Ok(());
    }

    let chrome = find_chrome().ok_or_else(|| {
        anyhow!(
            "Google Chrome was not found. Install Chrome/Chromium or set BOOTLEG_CLAUDE_CHROME to the browser binary."
        )
    })?;
    let profile = profile_dir();
    std::fs::create_dir_all(&profile).with_context(|| {
        format!(
            "Failed to create the BootlegClaude Chrome profile directory {}",
            profile.display()
        )
    })?;

    debug!(
        "Launching Chrome for BootlegClaude ({}), profile {}",
        chrome.display(),
        profile.display()
    );

    let mut child = Command::new(&chrome)
        .arg(format!("--remote-debugging-port={port}"))
        .arg(format!("--user-data-dir={}", profile.display()))
        .arg("--no-first-run")
        .arg("--no-default-browser-check")
        .arg("--disable-blink-features=AutomationControlled")
        .arg("--window-size=1280,900")
        .arg(CLAUDE_NEW_URL)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("Failed to launch Chrome ({})", chrome.display()))?;

    // Reap the browser process when it eventually exits; Chrome outlives mia.
    std::thread::spawn(move || {
        let _ = child.wait();
    });

    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    while tokio::time::Instant::now() < deadline {
        if devtools_alive(client, port).await {
            return Ok(());
        }
        sleep(Duration::from_millis(300)).await;
    }

    bail!(
        "Chrome did not open its DevTools endpoint on port {port} within 30s. If a Chrome window using the BootlegClaude profile ({}) is already running without remote debugging, close it and try again.",
        profile.display()
    )
}

#[derive(Debug, Clone, Deserialize)]
struct TargetInfo {
    id: String,
    #[serde(rename = "type")]
    kind: String,
    url: String,
    #[serde(rename = "webSocketDebuggerUrl")]
    ws_url: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Tab {
    #[allow(dead_code)]
    pub id: String,
    pub ws_url: String,
    #[allow(dead_code)]
    pub url: String,
}

/// Find the tab used for claude.ai, or open a new one.
pub async fn find_or_create_claude_tab(client: &reqwest::Client, port: u16) -> Result<Tab> {
    let list_url = format!("http://127.0.0.1:{port}/json/list");
    let response = client
        .get(&list_url)
        .send()
        .await
        .context("Failed to query the Chrome DevTools target list")?
        .error_for_status()
        .context("Chrome DevTools /json/list returned an error")?;
    let targets: Vec<TargetInfo> = response
        .json()
        .await
        .context("Failed to parse the Chrome DevTools target list")?;

    let pages: Vec<TargetInfo> = targets
        .into_iter()
        .filter(|t| t.kind == "page" && t.ws_url.is_some())
        .collect();

    if let Some(tab) = pages
        .iter()
        .find(|t| t.url.starts_with("https://claude.ai/"))
        .or_else(|| {
            pages
                .iter()
                .find(|t| t.url == "about:blank" || t.url.starts_with("chrome://newtab"))
        })
    {
        return Ok(Tab {
            id: tab.id.clone(),
            ws_url: tab.ws_url.clone().unwrap(),
            url: tab.url.clone(),
        });
    }

    // No usable tab: open one.
    let new_url = format!("http://127.0.0.1:{port}/json/new");
    let response = client
        .put(&new_url)
        .query(&[("url", CLAUDE_NEW_URL)])
        .send()
        .await
        .context("Failed to open a new Chrome tab for claude.ai")?;
    if !response.status().is_success() {
        bail!(
            "Chrome refused to open a new tab for claude.ai: {}",
            response.status()
        );
    }
    let tab: TargetInfo = response
        .json()
        .await
        .context("Failed to parse the new Chrome tab info")?;
    let ws_url = tab
        .ws_url
        .ok_or_else(|| anyhow!("Chrome did not return a DevTools WebSocket URL for the new tab"))?;

    Ok(Tab {
        id: tab.id,
        ws_url,
        url: tab.url,
    })
}

/// A tiny WebSocket client for the Chrome DevTools Protocol.
///
/// Chrome's DevTools endpoints speak plain ws:// on localhost, so a small
/// hand-rolled RFC 6455 client avoids pulling in an extra dependency.
pub struct CdpClient {
    stream: TcpStream,
    pending: Vec<u8>,
    next_id: u64,
}

impl CdpClient {
    /// Connect to a `ws://host:port/path` DevTools endpoint.
    pub async fn connect(ws_url: &str) -> Result<Self> {
        let rest = ws_url
            .strip_prefix("ws://")
            .ok_or_else(|| anyhow!("Unsupported DevTools URL (expected ws://): {ws_url}"))?;
        let (hostport, path) = match rest.find('/') {
            Some(idx) => (&rest[..idx], &rest[idx..]),
            None => (rest, "/"),
        };
        let (host, port) = match hostport.rsplit_once(':') {
            Some((host, port)) => (
                host,
                port.parse::<u16>()
                    .with_context(|| format!("Invalid port in DevTools URL: {ws_url}"))?,
            ),
            None => (hostport, 80u16),
        };

        let mut stream = TcpStream::connect((host, port))
            .await
            .with_context(|| format!("Failed to connect to Chrome DevTools at {host}:{port}"))?;
        let _ = stream.set_nodelay(true);

        let key: [u8; 16] = rand::random::<u128>().to_le_bytes();
        let request = format!(
            "GET {path} HTTP/1.1\r\nHost: {hostport}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {}\r\nSec-WebSocket-Version: 13\r\n\r\n",
            base64_encode(&key)
        );
        stream
            .write_all(request.as_bytes())
            .await
            .context("Failed to send the WebSocket handshake to Chrome")?;

        let mut buf: Vec<u8> = Vec::new();
        let mut tmp = [0u8; 4096];
        let header_end = loop {
            if let Some(pos) = find_subsequence(&buf, b"\r\n\r\n") {
                break pos;
            }
            let read = stream
                .read(&mut tmp)
                .await
                .context("Failed to read the WebSocket handshake response")?;
            if read == 0 {
                bail!("Chrome closed the connection during the WebSocket handshake");
            }
            buf.extend_from_slice(&tmp[..read]);
            if buf.len() > 64 * 1024 {
                bail!("WebSocket handshake response was unexpectedly large");
            }
        };

        let status_line = String::from_utf8_lossy(&buf[..header_end])
            .lines()
            .next()
            .unwrap_or_default()
            .to_string();
        if !status_line.contains(" 101") {
            bail!("Chrome rejected the WebSocket handshake: {status_line}");
        }

        let pending = buf[header_end + 4..].to_vec();
        Ok(Self {
            stream,
            pending,
            next_id: 0,
        })
    }

    /// Send a CDP command and wait for its response, ignoring events.
    pub async fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        let id = self.next_id + 1;
        self.next_id = id;
        let message = json!({ "id": id, "method": method, "params": params });
        self.write_frame(0x1, message.to_string().as_bytes())
            .await?;

        loop {
            let text = self.read_message().await?;
            let Ok(value) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            if value.get("id").and_then(Value::as_u64) == Some(id) {
                if let Some(err) = value.get("error").filter(|e| !e.is_null()) {
                    bail!("CDP {method} failed: {err}");
                }
                return Ok(value.get("result").cloned().unwrap_or(Value::Null));
            }
            // CDP events have no request id; they are not needed here.
        }
    }

    /// Evaluate a JavaScript expression in the page and return its value.
    pub async fn evaluate(&mut self, expression: &str) -> Result<Value> {
        let result = self
            .call(
                "Runtime.evaluate",
                json!({
                    "expression": expression,
                    "returnByValue": true,
                    "awaitPromise": true,
                    "userGesture": true,
                }),
            )
            .await?;

        if let Some(exc) = result.get("exceptionDetails").filter(|v| !v.is_null()) {
            let message = exc
                .pointer("/exception/description")
                .and_then(Value::as_str)
                .or_else(|| exc.get("text").and_then(Value::as_str))
                .unwrap_or("unknown JavaScript exception");
            bail!("Page JavaScript exception: {message}");
        }

        Ok(result
            .pointer("/result/value")
            .cloned()
            .unwrap_or(Value::Null))
    }

    /// Set files on a file `<input>` element (used to attach the prompt file).
    pub async fn set_file_input(&mut self, selector: &str, files: &[String]) -> Result<()> {
        self.call("DOM.enable", json!({})).await?;
        let document = self.call("DOM.getDocument", json!({ "depth": 0 })).await?;
        let root_id = document
            .pointer("/root/nodeId")
            .and_then(Value::as_i64)
            .ok_or_else(|| anyhow!("DOM.getDocument did not return a root node"))?;
        let node = self
            .call(
                "DOM.querySelector",
                json!({ "nodeId": root_id, "selector": selector }),
            )
            .await?;
        let node_id = node.get("nodeId").and_then(Value::as_i64).unwrap_or(0);
        if node_id == 0 {
            bail!("Could not find the file input element on the claude.ai page ({selector})");
        }
        self.call(
            "DOM.setFileInputFiles",
            json!({ "files": files, "nodeId": node_id }),
        )
        .await?;
        Ok(())
    }

    /// Send an Enter key press to the focused element.
    pub async fn press_enter(&mut self) -> Result<()> {
        self.press_key("Enter", "Enter", 13).await
    }

    /// Send an Escape key press to the focused element.
    pub async fn press_escape(&mut self) -> Result<()> {
        self.press_key("Escape", "Escape", 27).await
    }

    async fn press_key(&mut self, key: &str, code: &str, vk: i64) -> Result<()> {
        let down = json!({
            "type": "rawKeyDown",
            "key": key,
            "code": code,
            "windowsVirtualKeyCode": vk,
            "nativeVirtualKeyCode": vk,
        });
        self.call("Input.dispatchKeyEvent", down).await?;
        let up = json!({
            "type": "keyUp",
            "key": key,
            "code": code,
            "windowsVirtualKeyCode": vk,
            "nativeVirtualKeyCode": vk,
        });
        self.call("Input.dispatchKeyEvent", up).await?;
        Ok(())
    }

    async fn write_frame(&mut self, opcode: u8, payload: &[u8]) -> Result<()> {
        let mut frame = Vec::with_capacity(payload.len() + 14);
        frame.push(0x80 | opcode);
        let len = payload.len();
        if len < 126 {
            frame.push(0x80 | len as u8);
        } else if len <= u16::MAX as usize {
            frame.push(0x80 | 126);
            frame.extend_from_slice(&(len as u16).to_be_bytes());
        } else {
            frame.push(0x80 | 127);
            frame.extend_from_slice(&(len as u64).to_be_bytes());
        }
        let mask: [u8; 4] = rand::random::<u32>().to_le_bytes();
        frame.extend_from_slice(&mask);
        frame.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
        self.stream
            .write_all(&frame)
            .await
            .context("Failed to write a CDP WebSocket frame")?;
        Ok(())
    }

    async fn read_message(&mut self) -> Result<String> {
        let mut message: Vec<u8> = Vec::new();
        let mut message_opcode: Option<u8> = None;

        loop {
            let header = self.read_exact(2).await?;
            let fin = header[0] & 0x80 != 0;
            let opcode = header[0] & 0x0F;
            let masked = header[1] & 0x80 != 0;
            let mut len = (header[1] & 0x7F) as u64;
            if len == 126 {
                let ext = self.read_exact(2).await?;
                len = u16::from_be_bytes([ext[0], ext[1]]) as u64;
            } else if len == 127 {
                let ext = self.read_exact(8).await?;
                len = u64::from_be_bytes(ext.as_slice().try_into().unwrap());
            }
            if len > 256 * 1024 * 1024 {
                bail!("CDP WebSocket frame too large ({len} bytes)");
            }
            let mask = if masked {
                Some(self.read_exact(4).await?)
            } else {
                None
            };
            let mut payload = vec![0u8; len as usize];
            self.read_exact_into(&mut payload).await?;
            if let Some(mask) = mask {
                for (i, byte) in payload.iter_mut().enumerate() {
                    *byte ^= mask[i % 4];
                }
            }

            match opcode {
                0x9 => {
                    // Ping -> Pong
                    self.write_frame(0xA, &payload).await?;
                    continue;
                }
                0xA => continue, // Pong
                0x8 => bail!("Chrome closed the DevTools WebSocket"),
                0x1 | 0x2 => {
                    message_opcode = Some(opcode);
                    message = payload;
                }
                0x0 => message.extend_from_slice(&payload),
                _ => continue,
            }

            if fin {
                if message_opcode.is_some() {
                    return Ok(String::from_utf8_lossy(&message).into_owned());
                }
                message.clear();
            }
        }
    }

    async fn read_exact(&mut self, n: usize) -> Result<Vec<u8>> {
        let mut out = vec![0u8; n];
        self.read_exact_into(&mut out).await?;
        Ok(out)
    }

    async fn read_exact_into(&mut self, out: &mut [u8]) -> Result<()> {
        let mut copied = 0usize;
        while copied < out.len() {
            if !self.pending.is_empty() {
                let take = (out.len() - copied).min(self.pending.len());
                out[copied..copied + take].copy_from_slice(&self.pending[..take]);
                self.pending.drain(..take);
                copied += take;
                continue;
            }
            let read = self
                .stream
                .read(&mut out[copied..])
                .await
                .context("Failed to read from the DevTools WebSocket")?;
            if read == 0 {
                bail!("Chrome closed the DevTools WebSocket");
            }
            copied += read;
        }
        Ok(())
    }
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

fn find_subsequence(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_known_vectors() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
        let key: [u8; 16] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
        assert_eq!(base64_encode(&key), "AQIDBAUGBwgJCgsMDQ4PEA==");
    }

    #[test]
    fn finds_subsequence() {
        assert_eq!(find_subsequence(b"abc\r\n\r\nxyz", b"\r\n\r\n"), Some(3));
        assert_eq!(find_subsequence(b"abc", b"\r\n\r\n"), None);
    }
}
