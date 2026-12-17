use crate::settings::Settings;
use eventsource_stream::Eventsource;
use futures_util::StreamExt;
use reqwest::{Client, Method, Response, StatusCode};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{json, Value};

const GO: &str = "https://opencode.ai/inference/go";

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Role {
    User,
    Assistant,
}

#[derive(Deserialize, Serialize)]
pub struct Message {
    role: Role,
    content: String,
}

#[derive(Deserialize, Serialize)]
pub struct Model {
    id: String,
    name: String,
    #[serde(rename = "type", skip_serializing)]
    kind: String,
}

#[derive(Deserialize)]
struct Models {
    data: Vec<Model>,
}

#[derive(Deserialize)]
struct Completion {
    choices: Vec<Choice>,
}

#[derive(Deserialize)]
struct Choice {
    message: Answer,
}

#[derive(Deserialize)]
struct Answer {
    content: Option<String>,
}

#[derive(Deserialize)]
struct CompletionDelta {
    #[serde(default)]
    choices: Vec<DeltaChoice>,
    error: Option<Value>,
}

#[derive(Deserialize)]
struct DeltaChoice {
    #[serde(default)]
    index: u32,
    delta: Option<Answer>,
    finish_reason: Option<String>,
}

#[derive(Deserialize, Serialize)]
pub struct Usage {
    usage: GoUsage,
}

#[derive(Deserialize, Serialize)]
struct GoUsage {
    rolling: Meter,
    weekly: Meter,
    monthly: Meter,
}

#[derive(Deserialize, Serialize)]
struct Meter {
    percent: u32,
}

pub async fn models(client: &Client) -> Result<Vec<Model>, String> {
    let list: Models = request(client, Method::GET, "/v1/models", None, None, None).await?;
    Ok(list
        .data
        .into_iter()
        .filter(|model| model.kind == "chat")
        .collect())
}

pub async fn check(client: &Client, key: &str) -> Result<Usage, String> {
    request(client, Method::GET, "/v1/usage", Some(key), None, None).await
}

pub async fn reply(
    client: &Client,
    key: &str,
    session: uuid::Uuid,
    settings: &Settings,
    messages: Vec<Message>,
    mut on_text: impl FnMut(&str) -> Result<(), String>,
) -> Result<String, String> {
    if messages.len() > 25
        || !matches!(
            messages.last().map(|message| &message.role),
            Some(Role::User)
        )
        || messages.iter().any(|message| {
            message.content.trim().is_empty() || message.content.chars().count() > 12_000
        })
    {
        return Err("Не удалось отправить историю разговора. Начните новый разговор.".into());
    }
    let system = if settings.topic.is_empty() {
        settings.prompt.clone()
    } else {
        format!("{}\n\nТема разговора: {}", settings.prompt, settings.topic)
    };
    let mut history = vec![json!({"role": "system", "content": system})];
    history.extend(messages.into_iter().map(|message| json!(message)));
    let body = json!({
        "model": settings.model,
        "messages": history,
        "max_tokens": 4096,
        "stream": true
    });
    let response = request_response(
        client,
        Method::POST,
        "/openai/v1/chat/completions",
        Some(key),
        Some(session),
        Some(body),
    )
    .await?;

    let mut text = String::new();
    if response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.starts_with("application/json"))
    {
        let answer: Completion = response.json().await.map_err(|_| invalid_response())?;
        if let Some(content) = answer
            .choices
            .into_iter()
            .next()
            .and_then(|choice| choice.message.content)
        {
            on_text(&content)?;
            text = content;
        }
    } else {
        let mut events = response.bytes_stream().eventsource();
        let mut finished = false;
        while let Some(event) = events.next().await {
            let event = event.map_err(|_| incomplete_response())?;
            if event.data == "[DONE]" {
                finished = true;
                break;
            }
            if event.data.is_empty() {
                continue;
            }
            let delta: CompletionDelta =
                serde_json::from_str(&event.data).map_err(|_| invalid_response())?;
            if let Some(error) = delta.error {
                let detail = error
                    .get("message")
                    .and_then(Value::as_str)
                    .map(|message| safe_detail(message, Some(key)))
                    .unwrap_or_default();
                return Err(format!("OpenCode Go прервал генерацию. {detail}")
                    .trim_end()
                    .to_owned());
            }
            if let Some(choice) = delta.choices.into_iter().find(|choice| choice.index == 0) {
                if let Some(content) = choice.delta.and_then(|delta| delta.content) {
                    if !content.is_empty() {
                        on_text(&content)?;
                        text.push_str(&content);
                    }
                }
                finished |= choice.finish_reason.is_some();
            }
        }
        if !finished {
            return Err(incomplete_response());
        }
    }
    if text.trim().is_empty() {
        return Err(
            "Модель вернула пустой ответ. Попробуйте ещё раз или выберите другую модель.".into(),
        );
    }
    Ok(text)
}

fn invalid_response() -> String {
    "OpenCode Go вернул ответ неизвестного формата.".into()
}

fn incomplete_response() -> String {
    "Поток OpenCode Go прервался до конца ответа.".into()
}

async fn request<T: DeserializeOwned>(
    client: &Client,
    method: Method,
    route: &str,
    key: Option<&str>,
    session: Option<uuid::Uuid>,
    body: Option<Value>,
) -> Result<T, String> {
    request_response(client, method, route, key, session, body)
        .await?
        .json()
        .await
        .map_err(|_| invalid_response())
}

async fn request_response(
    client: &Client,
    method: Method,
    route: &str,
    key: Option<&str>,
    session: Option<uuid::Uuid>,
    body: Option<Value>,
) -> Result<Response, String> {
    let mut call = client.request(method, format!("{GO}{route}"));
    if let Some(key) = key {
        call = call.bearer_auth(key);
    }
    if let Some(session) = session {
        call = call.header("x-opencode-session", session.to_string());
    }
    if let Some(body) = body {
        call = call.json(&body);
    }
    let response = call.send().await.map_err(|error| {
        if error.is_timeout() {
            "OpenCode Go долго не отвечает. Попробуйте ещё раз.".to_owned()
        } else {
            "Не удалось связаться с OpenCode Go. Проверьте подключение к интернету.".to_owned()
        }
    })?;
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }

    let summary = match status {
        StatusCode::UNAUTHORIZED => "Проверьте API-ключ OpenCode Go.",
        StatusCode::FORBIDDEN => {
            "OpenCode Go отклонил запрос. Проверьте подписку и доступ к модели."
        }
        StatusCode::TOO_MANY_REQUESTS => "Достигнут лимит OpenCode Go. Попробуйте позже.",
        _ => "OpenCode Go не завершил запрос.",
    };
    let body = response.json::<Value>().await.unwrap_or_default();
    let detail = body
        .pointer("/error/message")
        .or_else(|| body.get("message"))
        .and_then(Value::as_str)
        .map(|message| safe_detail(message, key))
        .unwrap_or_default();
    Err(format!("{summary} (HTTP {}) {detail}", status.as_u16())
        .trim_end()
        .to_owned())
}

fn safe_detail(message: &str, key: Option<&str>) -> String {
    let redacted = match key {
        Some(key) => message.replace(key, "[ключ]"),
        None => message.to_owned(),
    };
    redacted.chars().take(360).collect()
}
