//! Single-profile, public OAuth client. Never surface request bodies, URLs or library errors.
#![cfg_attr(test, allow(dead_code))]
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine};
use reqwest::blocking::{Client, RequestBuilder, Response};
#[path = "chat_wire.rs"]
mod wire;
use ring::{
    digest,
    rand::{SecureRandom, SystemRandom},
    signature,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use url::Url;
#[cfg(target_os = "android")]
pub(crate) use wire::ReplyGate;
type R<T> = Result<T, &'static str>;
const AUTH: &str = "https://auth.openai.com";
const RESOURCE: &str = "https://api.openai.com/v1";
const TOKEN: &str = "https://auth.openai.com/api/accounts/oauth/token";
const DYNAMIC: &str = "dynamic_agent_client";
const NETWORK: &str = "Нет связи с OpenAI. Проверь сеть и повтори попытку.";
const INVALID: &str = "Не удалось проверить ответ OpenAI. Повтори вход.";
const LOGIN: &str = "Выйди из ChatGPT и подключись заново.";
const DENIED: &str = "Нет доступа к моделям. Проверь разрешение на использование плана ChatGPT.";
pub(crate) const STOPPED: &str =
    "Ожидание остановлено. Вопрос в редакторе. Отправленные данные могли быть обработаны.";
const CANCEL: &str = "Вход отменён.";
const BROKEN: &str = "Связь оборвалась до завершения ответа.";
const TIMEOUT: &str = "Время ожидания ответа OpenAI истекло.";
const LIMIT: &str = "Лимит запроса достигнут. Проверь расход в настройках ChatGPT.";
const RETRY_LATER: &str = "Сейчас OpenAI не может проверить доступ по подписке. Попробуй позже.";
const UNSUPPORTED:&str="В этом режиме ChatGPT не поддерживает часть запроса. Выбери другую модель или проверь вложение.";
const TOO_LARGE: &str = "Запрос превышает лимит размера для модели.";
const TOO_LONG: &str = "Ответ превысил ограничение DayVector.";
const INVALID_STREAM: &str = "Не удалось прочитать поток ответа OpenAI.";
const SERVER: &str = "Ошибка на стороне OpenAI. Попробуй позже.";

/// Only interpret provider error codes and a known parameter name. Provider
/// free text may contain user data. Never guess a sign-out from a 400.
fn response_error(status: u16, bytes: &[u8]) -> &'static str {
    let error = serde_json::from_slice::<Value>(bytes).unwrap_or(Value::Null);
    let code = error["error"]["code"]
        .as_str()
        .or_else(|| error["code"].as_str());
    if matches!(status, 400 | 422)
        && error["error"]["param"].as_str().is_some_and(|field| {
            matches!(field, "parallel_tool_calls" | "tool_choice" | "tools")
                || field.starts_with("tools[")
                || field.starts_with("tools.")
        })
    {
        return "Выбранная модель отклонила инструменты агента. Выбери другую модель. Изменений нет.";
    }
    match code {
        Some(
            "subscription_sharing_unsupported_capability"
            | "subscription_sharing_usage_limit_exceeded"
            | "subscription_sharing_user_not_eligible"
            | "subscription_sharing_usage_unavailable"
            | "subscription_sharing_user_unavailable"
            | "context_length_exceeded"
            | "model_not_found"
            | "unsupported_model"
            | "request_too_large",
        ) => stream_failure(&error),
        _ => check_status(status).err().unwrap_or(NETWORK),
    }
}
fn stream_failure(event: &Value) -> &'static str {
    // Only known codes. Provider messages may quote private input.
    let code = [
        "/response/incomplete_details/reason",
        "/response/error/code",
        "/error/code",
        "/code",
    ]
    .into_iter()
    .find_map(|path| event.pointer(path)?.as_str());
    match code {
        Some("max_output_tokens" | "length") => "Модель исчерпала лимит длины ответа.",
        Some("context_length_exceeded" | "request_too_large") => TOO_LARGE,
        Some(
            "rate_limit_exceeded"
            | "insufficient_quota"
            | "subscription_sharing_usage_limit_exceeded",
        ) => LIMIT,
        Some(
            "subscription_sharing_usage_unavailable" | "subscription_sharing_user_unavailable",
        ) => RETRY_LATER,
        Some("subscription_sharing_user_not_eligible") => DENIED,
        Some("subscription_sharing_unsupported_capability") => UNSUPPORTED,
        Some("content_filter" | "content_policy_violation") => "Фильтр OpenAI остановил ответ.",
        Some("model_not_found" | "unsupported_model") => "Выбранная модель недоступна.",
        Some("timeout" | "request_timeout") => TIMEOUT,
        Some("server_error" | "overloaded") => SERVER,
        _ if event["type"] == "response.incomplete" => "Модель вернула незавершённый ответ.",
        _ => "OpenAI сообщил об ошибке при подготовке ответа.",
    }
}
fn stream_io(e: std::io::Error) -> &'static str {
    if e.kind() == std::io::ErrorKind::TimedOut
        || e.get_ref()
            .and_then(|source| source.downcast_ref::<reqwest::Error>())
            .is_some_and(reqwest::Error::is_timeout)
    {
        TIMEOUT
    } else {
        BROKEN
    }
}
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
fn random() -> R<String> {
    let mut buf = [0; 48];
    SystemRandom::new().fill(&mut buf).map_err(|_| INVALID)?;
    Ok(B64.encode(buf))
}
fn challenge(verifier: &str) -> String {
    B64.encode(digest::digest(&digest::SHA256, verifier.as_bytes()))
}
#[derive(Default, Serialize, Deserialize)]
pub struct Profile {
    pub host: String,
    client: String,
    subject: String,
    session: Option<Session>,
}
#[derive(Serialize, Deserialize)]
struct Session {
    access: String,
    refresh: String,
    id: String,
    scope: String,
    expires: u64,
}
impl Profile {
    pub fn owner(&self) -> &str {
        &self.subject
    }
    pub fn active(&self) -> bool {
        self.session.is_some()
    }
    pub fn registered(&self) -> bool {
        !self.client.is_empty()
    }
    pub fn clear(&mut self) {
        self.session = None;
    }
}
pub struct Pending {
    listener: TcpListener,
    redirect: String,
    state: String,
    nonce: String,
    verifier: String,
    client: String,
}
impl Pending {
    pub fn start(profile: &Profile) -> R<(Self, Url)> {
        let listener =
            TcpListener::bind("127.0.0.1:0").map_err(|_| "Локальный порт недоступен.")?;
        listener.set_nonblocking(true).map_err(|_| INVALID)?;
        let redirect = format!(
            "http://{}/auth/callback",
            listener.local_addr().map_err(|_| INVALID)?
        );
        let p = Self {
            listener,
            redirect,
            state: random()?,
            nonce: random()?,
            verifier: random()?,
            client: profile.client.clone(),
        };
        let mut url =
            Url::parse("https://auth.openai.com/api/accounts/authorize").map_err(|_| INVALID)?;
        url.query_pairs_mut().extend_pairs([
            (
                "client_id",
                if profile.registered() {
                    &p.client
                } else {
                    DYNAMIC
                },
            ),
            ("ext_agent_host_id", &profile.host),
            ("response_type", "code"),
            ("redirect_uri", &p.redirect),
            (
                "scope",
                "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct",
            ),
            ("resource", RESOURCE),
            ("nonce", &p.nonce),
            ("state", &p.state),
            ("code_challenge_method", "S256"),
            ("code_challenge", &challenge(&p.verifier)),
        ]);
        if !profile.registered() {
            url.query_pairs_mut()
                .append_pair("agent_name_hint", "DayVector");
        }
        Ok((p, url))
    }
    // Ignore unrelated probes and malformed requests without consuming the pending state.
    fn callback(&self, request: &str) -> Option<R<(String, String)>> {
        let mut lines = request.lines();
        let path = lines
            .next()?
            .strip_prefix("GET ")?
            .strip_suffix(" HTTP/1.1")?;
        let query = path.strip_prefix("/auth/callback?")?;
        let mut hosts = lines
            .filter_map(|s| s.split_once(':'))
            .filter(|(k, _)| k.eq_ignore_ascii_case("host"));
        if hosts.next()?.1.trim() != self.listener.local_addr().ok()?.to_string()
            || hosts.next().is_some()
        {
            return None;
        }
        let mut params = std::collections::HashMap::new();
        for (k, v) in url::form_urlencoded::parse(query.as_bytes()) {
            if params.insert(k, v).is_some() {
                return None;
            }
        }
        if params.get("state")? != &self.state || params.get("iss").is_some_and(|v| v != AUTH) {
            return None;
        }
        if params.contains_key("error") {
            return Some(Err(CANCEL));
        }
        let client = params
            .get("client_id")
            .map(|s| s.as_ref())
            .unwrap_or(&self.client);
        if client.is_empty()
            || client == DYNAMIC
            || (!self.client.is_empty() && client != self.client)
            || client.len() > 256
        {
            return Some(Err(INVALID));
        }
        let code = params.get("code")?;
        if code.is_empty() {
            return None;
        }
        Some(Ok((client.to_string(), code.to_string())))
    }
    fn wait(&self, cancel: &AtomicBool) -> R<(String, String)> {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(300) {
            if cancel.load(Ordering::Acquire) {
                return Err(CANCEL);
            }
            let (mut stream, _) = match self.listener.accept() {
                Ok(s) => s,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(90));
                    continue;
                }
                _ => return Err(NETWORK),
            };
            let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
            let _ = stream.set_write_timeout(Some(Duration::from_secs(1)));
            let mut bytes = Vec::new();
            let mut buf = [0; 2048];
            let deadline = Instant::now() + Duration::from_secs(2);
            while bytes.len() < 16384 && Instant::now() < deadline {
                match stream.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => bytes.extend_from_slice(&buf[..n]),
                }
                if bytes.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            let result = std::str::from_utf8(&bytes)
                .ok()
                .and_then(|s| s.split_once("\r\n\r\n"))
                .and_then(|(head, _)| self.callback(head));
            let status = if result.is_some() {
                "200 OK"
            } else {
                "400 Bad Request"
            };
            let _=write!(stream,"HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\n\r\nВернись в DayVector, чтобы проверить результат входа.");
            if let Some(r) = result {
                return r;
            }
        }
        Err("Время входа истекло. Открой браузер снова.")
    }
    pub fn finish(self, http: &Client, profile: &mut Profile, cancel: &AtomicBool) -> R<()> {
        let (client, code) = self.wait(cancel)?;
        if cancel.load(Ordering::Acquire) {
            return Err(CANCEL);
        }
        let data = read_json(http.post(TOKEN).form(&[
            ("grant_type", "authorization_code"),
            ("client_id", &client),
            ("code", &code),
            ("code_verifier", &self.verifier),
            ("redirect_uri", &self.redirect),
            ("resource", RESOURCE),
        ]))?;
        let keys = read_json(http.get("https://auth.openai.com/.well-known/jwks.json"))?;
        let session = parse_session(&data, None)?;
        let sub = verify(&session.id, &keys, &client, Some(&self.nonce))?;
        if !profile.subject.is_empty() && sub != profile.subject {
            return Err("Выбран другой аккаунт. Вернись к прежнему профилю.");
        }
        profile.subject = sub;
        profile.client = client;
        profile.session = Some(session);
        Ok(())
    }
}
fn field<'a>(v: &'a Value, k: &str) -> R<&'a str> {
    v[k].as_str().filter(|s| !s.is_empty()).ok_or(INVALID)
}
fn decode(s: &str) -> R<Vec<u8>> {
    B64.decode(s).map_err(|_| INVALID)
}
fn verify(jwt: &str, keys: &Value, client: &str, nonce: Option<&str>) -> R<String> {
    let (signed, sig) = jwt.rsplit_once('.').ok_or(INVALID)?;
    let (h, p) = signed.split_once('.').ok_or(INVALID)?;
    let header: Value = serde_json::from_slice(&decode(h)?).map_err(|_| INVALID)?;
    let kid = field(&header, "kid")?;
    if header["alg"] != "RS256" {
        return Err(INVALID);
    }
    let key = keys["keys"]
        .as_array()
        .ok_or(INVALID)?
        .iter()
        .find(|k| k["kid"] == kid && k["kty"] == "RSA" && (k["use"].is_null() || k["use"] == "sig"))
        .ok_or(INVALID)?;
    signature::RsaPublicKeyComponents {
        n: decode(field(key, "n")?)?,
        e: decode(field(key, "e")?)?,
    }
    .verify(
        &signature::RSA_PKCS1_2048_8192_SHA256,
        signed.as_bytes(),
        &decode(sig)?,
    )
    .map_err(|_| INVALID)?;
    let claims: Value = serde_json::from_slice(&decode(p)?).map_err(|_| INVALID)?;
    let aud = &claims["aud"];
    if claims["iss"] != AUTH
        || !(aud == client
            || aud
                .as_array()
                .is_some_and(|a| a.iter().any(|v| v == client)))
        || (!claims["azp"].is_null() && claims["azp"] != client)
        || claims["exp"].as_u64().unwrap_or(0) <= now()
        || claims["nbf"].as_u64().unwrap_or(0) > now()
        || nonce.is_some_and(|v| claims["nonce"] != v)
    {
        return Err(INVALID);
    }
    Ok(field(&claims, "sub")?.into())
}
fn parse_session(data: &Value, old: Option<&Session>) -> R<Session> {
    let inherited = |key: &str, prev: Option<&String>| -> R<String> {
        if data.get(key).is_some() {
            Ok(field(data, key)?.into())
        } else {
            prev.cloned().ok_or(INVALID)
        }
    };
    let scope = inherited("scope", old.map(|s| &s.scope))?;
    if !scope
        .split_whitespace()
        .any(|s| s == "chatgpt.tokens.use.direct")
    {
        return Err(DENIED);
    }
    if !field(data, "token_type")?.eq_ignore_ascii_case("bearer") {
        return Err(INVALID);
    }
    Ok(Session {
        scope,
        id: inherited("id_token", old.map(|s| &s.id))?,
        refresh: inherited("refresh_token", old.map(|s| &s.refresh))?,
        access: field(data, "access_token")?.into(),
        expires: now()
            .checked_add(
                data["expires_in"]
                    .as_u64()
                    .filter(|v| *v > 0)
                    .ok_or(INVALID)?,
            )
            .ok_or(INVALID)?,
    })
}
pub fn http() -> R<Client> {
    Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(12))
        .timeout(Duration::from_secs(100))
        .build()
        .map_err(|_| NETWORK)
}
fn send(req: RequestBuilder) -> R<Response> {
    let res = req
        .send()
        .map_err(|e| if e.is_timeout() { TIMEOUT } else { NETWORK })?;
    check_status(res.status().as_u16())?;
    Ok(res)
}
fn response_client() -> R<wire::Transport> {
    let client = reqwest::Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(12))
        .timeout(Duration::from_secs(300))
        .build()
        .map_err(|_| NETWORK)?;
    wire::Transport::new(client)
}
fn check_status(status: u16) -> R<()> {
    match status {
        200 => Ok(()),
        401 => Err(LOGIN),
        403 => Err(DENIED),
        429 => Err(LIMIT),
        413 => Err(TOO_LARGE),
        408 | 504 => Err(TIMEOUT),
        500..=599 => Err(SERVER),
        400 | 422 => Err("OpenAI отклонил запрос. Проверь модель и вложения."),
        _ => Err(NETWORK),
    }
}
fn read_json(req: RequestBuilder) -> R<Value> {
    let mut data = Vec::new();
    send(req.timeout(Duration::from_secs(25)))?
        .take(2_000_001)
        .read_to_end(&mut data)
        .map_err(|_| NETWORK)?;
    if data.len() > 2_000_000 {
        return Err(INVALID);
    }
    serde_json::from_slice(&data).map_err(|_| INVALID)
}
impl Profile {
    pub fn refresh(&mut self, http: &Client) -> R<bool> {
        let old = self.session.as_ref().ok_or(LOGIN)?;
        if old.expires > now() + 90 {
            return Ok(false);
        }
        let data = read_json(http.post(TOKEN).form(&[
            ("grant_type", "refresh_token"),
            ("client_id", &self.client),
            ("refresh_token", &old.refresh),
            ("resource", RESOURCE),
        ]))?;
        let next = parse_session(&data, Some(old))?;
        if data.get("id_token").is_some() {
            let keys = read_json(http.get("https://auth.openai.com/.well-known/jwks.json"))?;
            if verify(&next.id, &keys, &self.client, None)? != self.subject {
                return Err(INVALID);
            }
        }
        self.session = Some(next);
        Ok(true)
    }
    pub fn revoke(&self, http: &Client) -> R<()> {
        let s = self.session.as_ref().ok_or(LOGIN)?;
        for _ in 0..2 {
            if send(
                http.post("https://auth.openai.com/api/accounts/oauth/revoke")
                    .timeout(Duration::from_secs(10))
                    .form(&[
                        ("token", s.refresh.as_str()),
                        ("token_type_hint", "refresh_token"),
                        ("client_id", &self.client),
                    ]),
            )
            .is_ok()
            {
                return Ok(());
            }
        }
        Err(NETWORK)
    }
    pub fn models(&self, http: &Client) -> R<Vec<(String, String)>> {
        let v = read_json(
            http.get(format!("{RESOURCE}/models"))
                .bearer_auth(&self.session.as_ref().ok_or(LOGIN)?.access),
        )?;
        catalog(&v)
    }
    pub fn analyze_all(
        &self,
        order: &crate::assignments::Order,
        recovery: bool,
        stop: &AtomicBool,
        progress: impl Fn(crate::full_analysis::Update) + Sync,
    ) -> R<String> {
        let transport = response_client()?;
        let endpoint = format!("{RESOURCE}/responses");
        let model = &order.request.model;
        let question = &order.request.question;
        use crate::full_analysis::{is_answer, Update};
        crate::full_analysis::execute(
            order,
            recovery,
            stop,
            |s| progress(Update::Status(s)),
            |instructions, block| {
                let body = json!({"model":model,"stream":true,"store":false,"instructions":instructions,
                "input":[{"role":"user","content":[{"type":"input_text","text":question},{"type":"input_text","text":block}]}]});
                transport.stream(
                    &endpoint,
                    &self.session.as_ref().ok_or(LOGIN)?.access,
                    body.to_string(),
                    stop,
                    |s| {
                        if is_answer(instructions) && !stop.load(Ordering::Acquire) {
                            progress(Update::Text(s.to_owned()))
                        }
                    },
                )
            },
        )
    }
    pub fn ask(
        &self,
        session: crate::agent::Session<'_>,
        model: &str,
        history: &[(String, String)],
        message: &str,
        long: Option<&crate::document::Document>,
        progress: impl FnMut(crate::full_analysis::Update),
    ) -> R<crate::agent::Reply> {
        use crate::full_analysis::Update;
        let transport = response_client()?;
        let endpoint = format!("{RESOURCE}/responses");
        let files = long.into_iter().chain(session.doc).collect::<Vec<_>>();
        let body = payload(model, history, message, &files);
        let stop = session.stop;
        session.run(
            body,
            |body, show| {
                transport.exchange(
                    &endpoint,
                    &self.session.as_ref().ok_or(LOGIN)?.access,
                    body.to_string(),
                    stop,
                    |text| {
                        if !stop.load(Ordering::Acquire) {
                            show(Update::Text(text.to_owned()));
                        }
                    },
                )
            },
            progress,
        )
    }
}
fn catalog(v: &Value) -> R<Vec<(String, String)>> {
    let models: Vec<_> = v["models"]
        .as_array()
        .ok_or(INVALID)?
        .iter()
        .filter(|m| m["visibility"] == "list")
        .filter_map(|m| {
            Some((
                field(m, "slug").ok()?.into(),
                field(m, "display_name").ok()?.into(),
            ))
        })
        .collect();
    if models.is_empty() {
        return Err(DENIED);
    }
    Ok(models)
}
fn payload(
    model: &str,
    history: &[(String, String)],
    message: &str,
    files: &[&crate::document::Document],
) -> Value {
    let mut input = Vec::new();
    for (q, a) in history {
        input.push(json!({"role":"user","content":q}));
        input.push(json!({"role":"assistant","content":a}));
    }
    let content = if files.is_empty() {
        json!(message)
    } else {
        let mut parts = vec![json!({"type":"input_text","text":message})];
        for (index, file) in files.iter().enumerate() {
            let start = parts.len();
            file.append(&mut parts);
            if index == 0 && files.len() > 1 {
                parts[start]["filename"] = json!("dictation.txt");
            }
        }
        Value::Array(parts)
    };
    input.push(json!({"role":"user","content":content}));
    let mut instructions = crate::proposal::INSTRUCTIONS.to_owned();
    if files.is_empty() {
        instructions.push_str("\nВ этом запросе нет подключённых файлов. Историю можно обсуждать, но не утверждай, что открыл прошлое вложение. Если нужны свежие данные JSON, предложи кнопку «Открыть последний JSON» при её наличии или «+» для выбора файла.");
    }
    json!({"model":model,"stream":true,"store":false,"input":input,
    "instructions":instructions})
}
#[cfg(test)]
fn stream(reader: impl Read) -> R<String> {
    read_stream(reader, |_| {})
}
#[cfg(test)]
fn read_stream(reader: impl Read, progress: impl FnMut(&str)) -> R<String> {
    read_completion(reader, progress)?.text_only()
}

/// Retained in the worker for a single stateless tool loop. Never serialized
/// to the chat archive, logs, notifications or the next user turn.
pub(crate) struct Completion {
    pub text: String,
    pub output: Vec<Value>,
}
impl Completion {
    fn text_only(self) -> R<String> {
        if self.output.iter().any(|v| v["type"] == "function_call") || self.text.trim().is_empty() {
            return Err(INVALID_STREAM);
        }
        Ok(self.text)
    }
}

fn read_completion(reader: impl Read, mut progress: impl FnMut(&str)) -> R<Completion> {
    let mut answer = String::new();
    let mut stream = reader.take(8_000_000);
    let mut done = String::new();
    for line in BufReader::new(&mut stream).lines() {
        let line = line.map_err(stream_io)?;
        let Some(data) = line.strip_prefix("data:") else {
            continue;
        };
        let data = data.trim();
        if data == "[DONE]" {
            return Err(BROKEN);
        }
        if data.is_empty() {
            continue;
        }
        let event: Value = serde_json::from_str(data).map_err(|_| INVALID_STREAM)?;
        match event["type"].as_str() {
            Some("response.output_text.delta") => {
                let delta = event["delta"].as_str().ok_or(INVALID_STREAM)?;
                if answer.len() + delta.len() > 64000 {
                    return Err(TOO_LONG);
                }
                answer.push_str(delta);
                progress(delta);
            }
            Some("response.output_text.done") => {
                if let Some(text) = event["text"].as_str() {
                    if !done.is_empty() {
                        done.push('\n');
                    }
                    if done.len() + text.len() > 64000 {
                        return Err(TOO_LONG);
                    }
                    done.push_str(text);
                }
            }
            Some("response.completed") => {
                if answer.is_empty() {
                    answer = done;
                }
                if let Some(outputs) = event["response"]["output"].as_array() {
                    let text = outputs
                        .iter()
                        .filter(|o| o["type"] == "message")
                        .flat_map(|o| o["content"].as_array().into_iter().flatten())
                        .filter(|c| c["type"] == "output_text")
                        .filter_map(|c| c["text"].as_str())
                        .collect::<Vec<_>>()
                        .join("\n");
                    if !text.is_empty() {
                        answer = text;
                    }
                }
                if answer.len() > 64000 {
                    return Err(TOO_LONG);
                }
                let output = event["response"]["output"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                let has_call = output.iter().any(|o| o["type"] == "function_call");
                let state = &event["response"]["status"];
                if (!state.is_null() || has_call) && state != "completed" {
                    return Err(BROKEN);
                }
                if !event["response"]["error"].is_null()
                    || !event["response"]["incomplete_details"].is_null()
                    || output.iter().any(|o| {
                        o.get("status")
                            .is_some_and(|v| !v.is_null() && v != "completed")
                    })
                {
                    return Err(INVALID_STREAM);
                }
                if answer.trim().is_empty() && !has_call {
                    return Err("Модель завершила ответ без текста.");
                }
                return Ok(Completion {
                    text: answer,
                    output,
                });
            }
            Some("error" | "response.failed" | "response.incomplete" | "response.cancelled") => {
                return Err(stream_failure(&event))
            }
            _ => {}
        }
    }
    Err(if stream.limit() == 0 {
        TOO_LONG
    } else {
        BROKEN
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pkce_rfc7636() {
        assert_eq!(
            challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }
    #[test]
    fn registration_and_loopback() {
        let (p, url) = Pending::start(&Profile {
            host: uuid::Uuid::new_v4().urn().to_string(),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(url.origin().ascii_serialization(), AUTH);
        assert!(!url.as_str().contains(&p.verifier));
        assert!(url.as_str().contains("agent_name_hint=DayVector"));
        let addr = p.listener.local_addr().unwrap();
        let state = p.state.clone();
        let t = std::thread::spawn(move || p.wait(&AtomicBool::new(false)).unwrap());
        for (state, expected) in [("wrong", "400"), (state.as_str(), "200")] {
            let mut socket = std::net::TcpStream::connect(addr).unwrap();
            write!(socket,"GET /auth/callback?code=test_code&state={state}&client_id=example HTTP/1.1\r\nHost: {addr}\r\n\r\n").unwrap();
            let mut response = String::new();
            socket.read_to_string(&mut response).unwrap();
            assert!(response.starts_with(&format!("HTTP/1.1 {expected}")));
            assert!(!response.contains("test_code"));
        }
        assert_eq!(t.join().unwrap(), ("example".into(), "test_code".into()));
    }
    #[test]
    fn callback_bound_to_attempt() {
        let (p, url) = Pending::start(&Profile {
            client: "known".into(),
            ..Default::default()
        })
        .unwrap();
        assert!(!url.as_str().contains("agent_name_hint"));
        let req = |extra: &str| {
            format!(
                "GET /auth/callback?state={}&code=c{extra} HTTP/1.1\r\nHost: {}",
                p.state,
                p.listener.local_addr().unwrap()
            )
        };
        assert!(p.callback(&req("&state=other")).is_none());
        assert!(p.callback(&req("&iss=other")).is_none());
        assert!(p
            .callback(&req("").replace("127.0.0.1", "localhost"))
            .is_none());
        assert_eq!(p.callback(&req("&client_id=other")), Some(Err(INVALID)));
        assert_eq!(p.callback(&req("&error=access_denied")), Some(Err(CANCEL)));
        assert_eq!(p.callback(&req("")), Some(Ok(("known".into(), "c".into()))));
        assert_eq!(p.wait(&AtomicBool::new(true)), Err(CANCEL));
    }
    #[test]
    fn signed_identity() {
        // Synthetic public fixture only. No private key or live account.
        let keys: Value = serde_json::from_str(include_str!("chat_test_public.json")).unwrap();
        let jwt = field(&keys, "valid").unwrap();
        assert_eq!(
            verify(jwt, &keys, "example", Some("nonce")).unwrap(),
            "synthetic"
        );
        assert!(verify(jwt, &keys, "other", Some("nonce")).is_err());
        assert!(verify(jwt, &keys, "example", Some("wrong")).is_err());
        assert!(verify(field(&keys, "expired").unwrap(), &keys, "example", None).is_err());
        let mut damaged = jwt.to_owned();
        let pos = jwt.rfind('.').unwrap() + 1;
        damaged.replace_range(
            pos..pos + 2,
            if &jwt[pos..pos + 2] == "AA" {
                "BB"
            } else {
                "AA"
            },
        );
        assert!(verify(&damaged, &keys, "example", None).is_err());
    }
    #[test]
    fn scoped_rotation() {
        let mut v = json!({"token_type":"Bearer","expires_in":3600,"access_token":"fake","refresh_token":"old","id_token":"test","scope":"openid chatgpt.tokens.use.direct"});
        let first = parse_session(&v, None).unwrap();
        v["scope"] = json!("chatgpt.tokens.use.direct.other");
        assert!(matches!(parse_session(&v, None), Err(DENIED)));
        let rotated=parse_session(&json!({"token_type":"bearer","expires_in":60,"access_token":"new","refresh_token":"rotated"}),Some(&first)).unwrap();
        assert_eq!(rotated.refresh, "rotated");
        assert_eq!(rotated.scope, first.scope);
        assert_eq!(rotated.access, "new");
    }
    #[test]
    fn plan_models_and_history() {
        let models=catalog(&json!({"models":[{"visibility":"hide","slug":"private","display_name":"H"},{"visibility":"list","slug":"visible","display_name":"Name"}]})).unwrap();
        assert_eq!(models, vec![("visible".into(), "Name".into())]);
        let p = payload("visible", &[("Q".into(), "A".into())], "И?", &[]);
        assert_eq!(p["input"][1]["role"], "assistant");
        assert_eq!(p["input"][2]["content"], "И?");
        assert_eq!(p["store"], false);
        assert_eq!(p["stream"], true);
    }
    #[test]
    fn document_only_on_current_question() {
        let f =
            crate::document::Document::new("secret.txt", "text/plain", b"sample".to_vec()).unwrap();
        let p = payload("demo", &[("q".into(), "a".into())], "extract", &[&f]);
        assert!(!p["instructions"]
            .as_str()
            .unwrap()
            .contains("нет подключённых файлов"));
        for history in [vec![], vec![("extract".into(), "ok".into())]] {
            let detached = payload("demo", &history, "Проверь JSON", &[]);
            assert!(detached["instructions"]
                .as_str()
                .unwrap()
                .contains("нет подключённых файлов"));
            assert_eq!(
                detached["input"].as_array().unwrap().last().unwrap()["content"],
                "Проверь JSON"
            );
        }
        assert_eq!(p["input"][0]["content"], "q");
        assert_eq!(p["input"][2]["content"][1]["type"], "input_file");
        assert!(!p.to_string().contains("secret.txt"));
        assert!(
            !payload("demo", &[("extract".into(), "ok".into())], "next", &[])
                .to_string()
                .contains("file_data")
        );
    }
    #[test]
    fn partial_answer_visible_but_not_committed() {
        let events = concat!(
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"До\"}\n\n",
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"брый день\"}\n\n",
            "data: {\"type\":\"response.incomplete\"}\n\n"
        );
        let mut display = String::new();
        assert!(read_stream(events.as_bytes(), |s| display.push_str(s)).is_err());
        assert_eq!(display, "Добрый день");
    }
    #[test]
    fn stream_errors_hide_provider_details() {
        for (event, expected) in [
            (
                json!({"type":"response.failed","response":{"error":{"code":"context_length_exceeded","message":"secret"}}}),
                TOO_LARGE,
            ),
            (
                json!({"type":"error","code":"rate_limit_exceeded","message":"secret"}),
                LIMIT,
            ),
            (
                json!({"type":"response.incomplete","response":{"incomplete_details":{"reason":"max_output_tokens"}}}),
                "Модель исчерпала лимит длины ответа.",
            ),
            (
                json!({"type":"error","code":"secret","message":"secret"}),
                "OpenAI сообщил об ошибке при подготовке ответа.",
            ),
        ] {
            assert_eq!(stream(format!("data:{event}\n").as_bytes()), Err(expected));
        }
        assert_eq!(stream_io(std::io::ErrorKind::TimedOut.into()), TIMEOUT);
        assert_eq!(stream(b"data: [DONE]\n".as_slice()), Err(BROKEN));
        assert_eq!(stream(b"data:{\n".as_slice()), Err(INVALID_STREAM));
    }
    #[test]
    fn tool_call_requires_an_explicit_complete_terminal_event() {
        let item = json!({"type":"function_call","name":"prepare_import","arguments":"{}","call_id":"test","status":"completed"});
        let interim = format!(
            "data: {}\n\n",
            json!({"type":"response.output_item.done","item":item})
        );
        for event in [
            json!({"type":"response.incomplete"}),
            json!({"type":"response.failed"}),
            json!({"type":"response.completed","response":{"output":[item]}}),
            json!({"type":"response.completed","response":{"status":"incomplete","output":[item]}}),
            json!({"type":"response.completed","response":{"status":"completed","error":{"code":"test"},"output":[item]}}),
            json!({"type":"response.completed","response":{"status":"completed","output":[{"type":"function_call","status":"in_progress"}]}}),
        ] {
            let wire = format!("{interim}data: {event}\n\n");
            assert!(read_completion(wire.as_bytes(), |_| panic!()).is_err());
        }
        assert!(read_completion(interim.as_bytes(), |_| panic!()).is_err());
        let end = json!({"type":"response.completed","response":{"status":"completed","error":null,"output":[item]}});
        let wire = format!("{interim}data: {end}\n\n");
        let c = read_completion(wire.as_bytes(), |_| panic!()).unwrap();
        assert!(c.text.is_empty());
        assert_eq!(c.output, [item]);
        assert!(c.text_only().is_err());
    }
    #[test]
    fn response_errors_hide_the_user_data_and_keep_account() {
        let msg=response_error(400,br#"{"error":{"code":"subscription_sharing_unsupported_capability","param":"tools[0]","message":"SECRET"}}"#);
        assert!(!msg.contains("SECRET") && msg.contains("инструменты"));
        assert_eq!(response_error(429, b"SECRET"), LIMIT);
        assert_eq!(
            response_error(
                503,
                br#"{"error":{"code":"subscription_sharing_usage_unavailable"}}"#
            ),
            RETRY_LATER
        );
        assert_eq!(
            response_error(400, br#"{"error":{"code":"context_length_exceeded"}}"#),
            TOO_LARGE
        );
        assert_ne!(response_error(400, b"SECRET"), LOGIN);
    }
    #[test]
    fn done_text_is_committed_only_with_completion() {
        let text =
            ":ping\r\ndata: {\"type\":\"response.output_text.done\",\"text\":\"итог\"}\r\n\r\n";
        assert_eq!(stream(text.as_bytes()), Err(BROKEN));
        assert_eq!(
            stream(format!("{text}data:{{\"type\":\"response.completed\"}}\n").as_bytes()).unwrap(),
            "итог"
        );
    }
    #[test]
    fn require_completion() {
        let partial="event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"answer\"}\n\n";
        assert!(stream(partial.as_bytes()).is_err());
        assert!(
            stream(format!("{partial}data: {{\"type\":\"response.failed\"}}\n").as_bytes())
                .is_err()
        );
        assert_eq!(
            stream(format!("{partial}data: {{\"type\":\"response.completed\"}}\n").as_bytes())
                .unwrap(),
            "answer"
        );
        assert_eq!(stream(br#"data: {"type":"response.completed","response":{"output":[{"type":"message","content":[{"type":"output_text","text":"ok"}]}]}}"#.as_slice()).unwrap(),"ok");
    }
}
