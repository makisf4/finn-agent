mod openrouter;

use anyhow::Result;
use anyhow::{Context, bail};
use futures_util::StreamExt;
use reqwest::{RequestBuilder, Response, StatusCode};
use serde_json::Value;
use tokio::time::{Duration, sleep};

pub use openrouter::OpenRouter as Backend;

/// Receives assistant text deltas as they stream in. Tool-call deltas are not
/// forwarded here; only user-visible answer text is.
pub type TextSink<'a> = &'a mut (dyn FnMut(&str) + Send);

// Provider responses contain text and JSON tool arguments, never binary
// artifacts. These budgets are deliberately much larger than a normal model
// turn while keeping a broken or hostile endpoint from growing memory without
// bound. The total budget also caps fields that are not accumulated below.
const MAX_SSE_LINE_BYTES: usize = 1024 * 1024;
const MAX_SSE_EVENT_BYTES: usize = 4 * 1024 * 1024;
const MAX_SSE_RESPONSE_BYTES: usize = 64 * 1024 * 1024;
// Provider error payloads are only used for a short diagnostic. 32 KiB leaves
// ample room for structured API errors while preventing an untrusted endpoint
// from making Finn buffer an arbitrarily large non-success response.
const MAX_PROVIDER_ERROR_BODY_BYTES: usize = 32 * 1024;

#[derive(Clone, Copy)]
struct SseLimits {
    line_bytes: usize,
    event_bytes: usize,
    response_bytes: usize,
}

const PROVIDER_SSE_LIMITS: SseLimits = SseLimits {
    line_bytes: MAX_SSE_LINE_BYTES,
    event_bytes: MAX_SSE_EVENT_BYTES,
    response_bytes: MAX_SSE_RESPONSE_BYTES,
};

/// Reads a streamed SSE response, invoking `on_event` for each `data:` payload
/// (excluding the terminal `[DONE]`). Returns once the stream ends.
pub(super) async fn read_sse(
    response: Response,
    on_event: impl FnMut(&str) -> Result<()>,
) -> Result<()> {
    read_sse_with_limits(response, on_event, PROVIDER_SSE_LIMITS).await
}

pub(super) async fn read_provider_error_body(response: Response) -> Result<String> {
    read_provider_error_body_with_limit(response, MAX_PROVIDER_ERROR_BODY_BYTES).await
}

async fn read_provider_error_body_with_limit(response: Response, limit: usize) -> Result<String> {
    let body = read_bounded_response_body(response, limit, "Provider error response").await?;
    Ok(String::from_utf8_lossy(&body).into_owned())
}

pub(super) async fn read_bounded_response_body(
    response: Response,
    limit: usize,
    description: &str,
) -> Result<Vec<u8>> {
    if response
        .content_length()
        .is_some_and(|length| length > limit as u64)
    {
        bail!("{description} exceeded the {limit} byte limit.");
    }

    let mut stream = response.bytes_stream();
    let mut body = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.with_context(|| format!("cannot read a {description} chunk"))?;
        let next_size = body
            .len()
            .checked_add(chunk.len())
            .filter(|size| *size <= limit)
            .with_context(|| format!("{description} exceeded the {limit} byte limit."))?;
        body.reserve(next_size - body.len());
        body.extend_from_slice(&chunk);
    }

    Ok(body)
}

async fn read_sse_with_limits(
    response: Response,
    mut on_event: impl FnMut(&str) -> Result<()>,
    limits: SseLimits,
) -> Result<()> {
    if response
        .content_length()
        .is_some_and(|length| length > limits.response_bytes as u64)
    {
        bail!(
            "Provider stream exceeded the {} byte response limit.",
            limits.response_bytes
        );
    }
    let mut stream = response.bytes_stream();
    let mut buffer = Vec::new();
    let mut event = String::new();
    let mut response_bytes = 0_usize;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.context("cannot read a streamed response chunk")?;
        response_bytes = response_bytes
            .checked_add(chunk.len())
            .filter(|size| *size <= limits.response_bytes)
            .with_context(|| {
                format!(
                    "Provider stream exceeded the {} byte response limit.",
                    limits.response_bytes
                )
            })?;
        buffer.extend_from_slice(&chunk);

        // SSE events are separated by a blank line. Process every complete
        // line in this chunk, then retain only the partial tail. Draining once
        // avoids repeatedly shifting a large response buffer.
        let mut consumed = 0_usize;
        while let Some(relative) = buffer[consumed..].iter().position(|byte| *byte == b'\n') {
            let newline = consumed + relative;
            if newline - consumed > limits.line_bytes {
                bail!(
                    "Provider stream line exceeded the {} byte limit.",
                    limits.line_bytes
                );
            }
            consume_sse_line(
                &buffer[consumed..newline],
                &mut event,
                &mut on_event,
                limits,
            )?;
            consumed = newline + 1;
        }
        if consumed > 0 {
            buffer.drain(..consumed);
        }
        if buffer.len() > limits.line_bytes {
            bail!(
                "Provider stream line exceeded the {} byte limit.",
                limits.line_bytes
            );
        }
    }

    if !buffer.is_empty() {
        if buffer.len() > limits.line_bytes {
            bail!(
                "Provider stream line exceeded the {} byte limit.",
                limits.line_bytes
            );
        }
        consume_sse_line(&buffer, &mut event, &mut on_event, limits)?;
    }
    dispatch_sse_event(&mut event, &mut on_event)?;
    Ok(())
}

fn consume_sse_line(
    mut line: &[u8],
    event: &mut String,
    on_event: &mut impl FnMut(&str) -> Result<()>,
    limits: SseLimits,
) -> Result<()> {
    if line.last() == Some(&b'\r') {
        line = &line[..line.len() - 1];
    }
    if line.is_empty() {
        return dispatch_sse_event(event, on_event);
    }
    let line = std::str::from_utf8(line).context("Provider stream returned non-UTF-8 SSE data")?;
    let Some(data) = line.strip_prefix("data:") else {
        return Ok(());
    };
    let data = data.strip_prefix(' ').unwrap_or(data).trim_end();
    let separator_bytes = usize::from(!event.is_empty());
    event
        .len()
        .checked_add(separator_bytes)
        .and_then(|size| size.checked_add(data.len()))
        .filter(|size| *size <= limits.event_bytes)
        .with_context(|| {
            format!(
                "Provider SSE event exceeded the {} byte limit.",
                limits.event_bytes
            )
        })?;
    if separator_bytes != 0 {
        event.push('\n');
    }
    event.push_str(data);
    Ok(())
}

fn dispatch_sse_event(
    event: &mut String,
    on_event: &mut impl FnMut(&str) -> Result<()>,
) -> Result<()> {
    if event.is_empty() {
        return Ok(());
    }
    let complete = std::mem::take(event);
    let data = complete.trim();
    if !data.is_empty() && data != "[DONE]" {
        on_event(data)?;
    }
    Ok(())
}

#[derive(Clone, Debug)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: String,
}

#[derive(Clone, Debug)]
pub struct ModelTurn {
    pub model: String,
    pub response_id: String,
    pub usage: Usage,
    pub used_untrusted_server_tool: bool,
    pub tool_calls: Vec<ToolCall>,
    pub answer: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Usage {
    pub input_tokens: u64,
    pub cached_input_tokens: u64,
    pub output_tokens: u64,
    pub reasoning_tokens: u64,
    pub total_tokens: u64,
    pub web_search_requests: u64,
    pub web_fetch_requests: u64,
    pub web_grounded_responses: u64,
}

pub(super) async fn send_with_retry(request: RequestBuilder, service: &str) -> Result<Response> {
    const ATTEMPTS: usize = 3;
    for attempt in 0..ATTEMPTS {
        let current = request
            .try_clone()
            .context("cannot clone HTTP request for retry")?;
        match current.send().await {
            Ok(response)
                if attempt + 1 < ATTEMPTS
                    && (response.status() == StatusCode::TOO_MANY_REQUESTS
                        || response.status().is_server_error()) =>
            {
                sleep(retry_delay(attempt)).await;
            }
            Ok(response) => return Ok(response),
            Err(error) if attempt + 1 < ATTEMPTS && error.is_timeout() => {
                sleep(retry_delay(attempt)).await;
            }
            Err(error) if attempt + 1 < ATTEMPTS && error.is_connect() => {
                sleep(retry_delay(attempt)).await;
            }
            Err(error) => return Err(error).with_context(|| format!("cannot reach {service}")),
        }
    }
    bail!("cannot reach {service} after {ATTEMPTS} attempts")
}

fn retry_delay(attempt: usize) -> Duration {
    Duration::from_millis(500 * (1_u64 << attempt))
}

/// Maximum number of history items retained before compaction.
pub(super) const MAX_HISTORY_ITEMS: usize = 128;

/// Drops the oldest history items when the log grows past `MAX_HISTORY_ITEMS`,
/// always trimming to a boundary where the retained window starts at a user
/// item. `is_user` identifies user items in each provider's own format.
///
/// If no user boundary is found in the trimmable window the history is left
/// unchanged, which is safe: the cap is a soft budget, not a hard invariant.
pub(super) fn compact_history<T>(history: &mut Vec<T>, is_user: impl Fn(&T) -> bool) {
    if history.len() <= MAX_HISTORY_ITEMS {
        return;
    }
    let target = history.len().saturating_sub(MAX_HISTORY_ITEMS);
    let split = history
        .iter()
        .enumerate()
        .skip(target)
        .find_map(|(index, item)| is_user(item).then_some(index));
    if let Some(split) = split {
        history.drain(..split);
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::task::JoinHandle;

    pub async fn mock_http_server(
        responses: Vec<(&'static str, &'static str)>,
    ) -> (String, JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let mut requests = Vec::new();
            for (status, body) in responses {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut buffer = vec![0_u8; 64 * 1024];
                let count = stream.read(&mut buffer).await.unwrap();
                requests.push(String::from_utf8_lossy(&buffer[..count]).into_owned());
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(response.as_bytes()).await.unwrap();
            }
            requests
        });
        (format!("http://{address}"), server)
    }

    /// Wraps Chat Completions SSE `data:` events into a `'static` body ending
    /// with `[DONE]`, suitable for the mock server.
    pub fn sse_body(events: &[serde_json::Value]) -> &'static str {
        let mut body = String::new();
        for event in events {
            body.push_str(&format!("data: {event}\n\n"));
        }
        body.push_str("data: [DONE]\n\n");
        Box::leak(body.into_boxed_str())
    }

    /// A single-chunk Chat Completions text answer stream.
    pub fn sse_text(id: &str, content: &str) -> &'static str {
        sse_body(&[
            serde_json::json!({"id": id, "choices": [{"delta": {"content": content}}]}),
            serde_json::json!({
                "id": id,
                "choices": [{"delta": {}, "finish_reason": "stop"}],
                "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
            }),
        ])
    }

    /// A Chat Completions response containing either content, tool calls, or
    /// both. Tool calls are emitted as complete indexed deltas.
    pub fn sse_chat(id: &str, mut delta: serde_json::Value) -> &'static str {
        if let Some(calls) = delta
            .get_mut("tool_calls")
            .and_then(|value| value.as_array_mut())
        {
            for (index, call) in calls.iter_mut().enumerate() {
                call["index"] = serde_json::json!(index);
            }
        }
        sse_body(&[
            serde_json::json!({"id": id, "choices": [{"delta": delta}]}),
            serde_json::json!({
                "id": id,
                "choices": [{"delta": {}, "finish_reason": "stop"}],
                "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
            }),
        ])
    }
}

pub(super) fn api_error_message(body: &str) -> String {
    let Ok(value) = serde_json::from_str::<Value>(body) else {
        return body.chars().take(500).collect();
    };
    let Some(message) = value.pointer("/error/message").and_then(Value::as_str) else {
        return body.chars().take(500).collect();
    };
    // OpenRouter wraps upstream failures in a generic message and preserves
    // the provider's own error in metadata; surface it, or diagnosing
    // provider-specific request rejections is guesswork.
    let provider = value
        .pointer("/error/metadata/provider_name")
        .and_then(Value::as_str);
    let raw = value
        .pointer("/error/metadata/raw")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|raw| !raw.is_empty() && *raw != message);
    match (provider, raw) {
        (Some(provider), Some(raw)) => {
            format!("{message} ({provider}: {})", truncate_chars(raw, 400))
        }
        (None, Some(raw)) => format!("{message} ({})", truncate_chars(raw, 400)),
        _ => message.to_owned(),
    }
}

fn truncate_chars(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

#[cfg(test)]
mod sse_tests {
    use super::*;

    async fn response(body: String) -> (Response, tokio::task::JoinHandle<Vec<String>>) {
        let body: &'static str = Box::leak(body.into_boxed_str());
        let (base_url, server) = test_support::mock_http_server(vec![("200 OK", body)]).await;
        let response = reqwest::Client::new().get(base_url).send().await.unwrap();
        (response, server)
    }

    #[tokio::test]
    async fn reads_complete_and_multiline_sse_events() {
        let (response, server) = response(
            "data: {\"value\":\ndata: 1}\n\ndata: {\"value\":2}\n\ndata: [DONE]\n\n".to_owned(),
        )
        .await;
        let mut events = Vec::new();
        read_sse_with_limits(
            response,
            |data| {
                events.push(data.to_owned());
                Ok(())
            },
            SseLimits {
                line_bytes: 64,
                event_bytes: 64,
                response_bytes: 256,
            },
        )
        .await
        .unwrap();

        assert_eq!(events, ["{\"value\":\n1}", "{\"value\":2}"]);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn rejects_an_oversized_sse_line() {
        let (response, server) = response("data: 12345678901234567890\n\n".to_owned()).await;
        let error = read_sse_with_limits(
            response,
            |_| Ok(()),
            SseLimits {
                line_bytes: 16,
                event_bytes: 64,
                response_bytes: 128,
            },
        )
        .await
        .unwrap_err();

        assert!(format!("{error:#}").contains("line exceeded the 16 byte limit"));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn rejects_an_oversized_multiline_sse_event() {
        let (response, server) = response("data: 12345678\ndata: 12345678\n\n".to_owned()).await;
        let error = read_sse_with_limits(
            response,
            |_| Ok(()),
            SseLimits {
                line_bytes: 32,
                event_bytes: 16,
                response_bytes: 128,
            },
        )
        .await
        .unwrap_err();

        assert!(format!("{error:#}").contains("SSE event exceeded the 16 byte limit"));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn rejects_an_oversized_total_sse_response() {
        let (response, server) = response("data: {}\n\n".to_owned()).await;
        let error = read_sse_with_limits(
            response,
            |_| Ok(()),
            SseLimits {
                line_bytes: 32,
                event_bytes: 32,
                response_bytes: 8,
            },
        )
        .await
        .unwrap_err();

        assert!(format!("{error:#}").contains("response limit"));
        server.await.unwrap();
    }
}

#[cfg(test)]
mod error_body_tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::task::JoinHandle;

    async fn raw_response(response: String) -> (Response, JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = [0_u8; 4096];
            assert!(stream.read(&mut request).await.unwrap() > 0);
            stream.write_all(response.as_bytes()).await.unwrap();
        });
        let response = reqwest::Client::new()
            .get(format!("http://{address}"))
            .send()
            .await
            .unwrap();
        (response, server)
    }

    #[tokio::test]
    async fn reads_an_error_body_within_the_diagnostic_limit() {
        let body = r#"{"error":{"message":"invalid request"}}"#;
        let raw = format!(
            "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let (response, server) = raw_response(raw).await;

        let result = read_provider_error_body_with_limit(response, body.len())
            .await
            .unwrap();

        assert_eq!(result, body);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn rejects_an_oversized_declared_error_body_before_reading_it() {
        let raw = "HTTP/1.1 400 Bad Request\r\nContent-Type: text/plain\r\nContent-Length: 9\r\nConnection: close\r\n\r\ntoo large"
            .to_owned();
        let (response, server) = raw_response(raw).await;

        let error = read_provider_error_body_with_limit(response, 8)
            .await
            .unwrap_err();

        assert!(format!("{error:#}").contains("8 byte limit"));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn rejects_an_oversized_chunked_error_body_while_streaming() {
        let raw = concat!(
            "HTTP/1.1 400 Bad Request\r\n",
            "Content-Type: text/plain\r\n",
            "Transfer-Encoding: chunked\r\n",
            "Connection: close\r\n\r\n",
            "5\r\n12345\r\n",
            "5\r\n67890\r\n",
            "0\r\n\r\n"
        )
        .to_owned();
        let (response, server) = raw_response(raw).await;
        assert_eq!(response.content_length(), None);

        let error = read_provider_error_body_with_limit(response, 8)
            .await
            .unwrap_err();

        assert!(format!("{error:#}").contains("8 byte limit"));
        server.await.unwrap();
    }
}

#[cfg(test)]
mod retry_tests {
    use super::*;

    #[tokio::test]
    async fn retries_transient_server_errors() {
        let (base_url, server) = test_support::mock_http_server(vec![
            (
                "500 Internal Server Error",
                r#"{"error":{"message":"one"}}"#,
            ),
            ("503 Service Unavailable", r#"{"error":{"message":"two"}}"#),
            ("200 OK", r#"{"ok":true}"#),
        ])
        .await;
        let client = reqwest::Client::new();
        let response = send_with_retry(client.get(base_url), "mock service")
            .await
            .unwrap();
        assert!(response.status().is_success());
        assert_eq!(server.await.unwrap().len(), 3);
    }

    #[test]
    fn api_error_message_surfaces_provider_detail() {
        // OpenRouter wraps upstream failures generically; the provider's own
        // error lives in metadata and must be surfaced for diagnosis.
        let wrapped = r#"{"error":{"message":"Provider returned error","code":400,
            "metadata":{"provider_name":"Anthropic",
            "raw":"messages.2.content.0: unexpected `text` block"}}}"#;
        assert_eq!(
            api_error_message(wrapped),
            "Provider returned error (Anthropic: messages.2.content.0: unexpected `text` block)"
        );

        let plain = r#"{"error":{"message":"invalid api key"}}"#;
        assert_eq!(api_error_message(plain), "invalid api key");

        assert_eq!(api_error_message("not json"), "not json");
    }
}
