//! Groq: Whisper transcription and LLM clean-up. All calls block.

use std::sync::OnceLock;
use std::time::Duration;

use serde::Deserialize;
use serde::de::DeserializeOwned;

/// Long recordings take a while to upload and transcribe.
const TIMEOUT: Duration = Duration::from_secs(300);

pub fn post(url: &str) -> ureq::RequestBuilder<ureq::typestate::WithBody> {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT
        .get_or_init(|| {
            ureq::Agent::config_builder().timeout_global(Some(TIMEOUT)).http_status_as_error(false).build().into()
        })
        .post(url)
}

pub fn read<T: DeserializeOwned>(response: Result<ureq::http::Response<ureq::Body>, ureq::Error>) -> Result<T, String> {
    let mut response = response.map_err(|e| e.to_string())?;
    let body = response.body_mut().read_to_string().map_err(|e| e.to_string())?;
    if !response.status().is_success() {
        return Err(format!("API Error ({}): {body}", response.status().as_u16()));
    }
    serde_json::from_str(&body).map_err(|e| format!("Unexpected API response: {e}"))
}

pub fn transcribe(base: &str, key: &str, model: &str, language: &str, wav: &[u8]) -> Result<String, String> {
    #[derive(Deserialize)]
    struct Response {
        text: Option<String>,
    }

    const BOUNDARY: &str = "voicewin-7d1f0c52b9e84a6c";
    let mut body = Vec::with_capacity(wav.len() + 1024);
    let mut field = |name: &str, value: &str| {
        body.extend_from_slice(
            format!("--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n").as_bytes(),
        );
    };
    field("model", model);
    if language != "multi" {
        field("language", language);
    }
    field("response_format", "json");
    body.extend_from_slice(
        format!(
            "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"recording.wav\"\r\n\
             Content-Type: audio/wav\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(wav);
    body.extend_from_slice(format!("\r\n--{BOUNDARY}--\r\n").as_bytes());

    let request = post(&format!("{base}/openai/v1/audio/transcriptions"))
        .header("Authorization", format!("Bearer {key}"))
        .header("Content-Type", format!("multipart/form-data; boundary={BOUNDARY}"));
    let response: Response = read(request.send(&body[..]))?;
    Ok(response.text.unwrap_or_default().trim().into())
}

/// Rewrites a transcript with the user's prompt.
pub fn enhance(base: &str, key: &str, model: &str, prompt: &str, text: &str) -> Result<String, String> {
    #[derive(Deserialize)]
    struct Response {
        choices: Vec<Choice>,
    }
    #[derive(Deserialize)]
    struct Choice {
        message: Reply,
    }
    #[derive(Deserialize)]
    struct Reply {
        content: Option<String>,
    }

    let mut body = serde_json::json!({
        "model": model,
        "messages": [
            {"role": "system", "content": prompt},
            {"role": "user", "content": format!("<TRANSCRIPT>\n{text}\n</TRANSCRIPT>")},
        ],
        "temperature": 0.3,
        "max_tokens": 4096,
    });
    if model.to_lowercase().contains("qwen") {
        body["reasoning_effort"] = "none".into();
    }
    let request = post(&format!("{base}/openai/v1/chat/completions")).header("Authorization", format!("Bearer {key}"));
    let response: Response = read(request.send_json(&body))?;
    let reply = response.choices.into_iter().next().and_then(|c| c.message.content).unwrap_or_default();
    Ok(strip_thinking(&reply).trim().into())
}

fn strip_thinking(mut text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    while let Some((before, rest)) = text.split_once("<think>") {
        let Some((_, after)) = rest.split_once("</think>") else { break };
        out.push_str(before);
        text = after;
    }
    out + text
}

#[cfg(test)]
mod tests {
    use super::strip_thinking;

    #[test]
    fn removes_closed_think_blocks_only() {
        assert_eq!(strip_thinking("<think>a\nb</think>one <think>c</think>two"), "one two");
        assert_eq!(strip_thinking("one <think>open"), "one <think>open");
    }
}
