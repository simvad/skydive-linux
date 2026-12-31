//! The ChatGPT plan of the person instead of an API key, through "Sign in with ChatGPT" for open-source apps:
//! https://developers.openai.com/siwc/token-sharing-open-source
use crate::{
    config::Config,
    llm::{ContentPart, LlmResponse, Message, Role, ToolCall, ToolDef},
    redact, secrets,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as BASE64, Engine};
use ring::{digest, rand::SecureRandom, signature};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    sync::RwLock,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::{mpsc, Mutex},
};

/// Where the account is in the keyring; also the name of the provider.
pub const SLOT: &str = "chatgpt";
const ISSUER: &str = "https://auth.openai.com";
const RESOURCE: &str = "https://api.openai.com/v1";
/// Only for the first time: the answer brings the name this computer keeps.
const NEW_CLIENT: &str = "dynamic_agent_client";
const PLAN: &str = "chatgpt.tokens.use.direct";
const SCOPE: &str = "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";
const CALLBACK: &str = "/auth/callback";
/// The plan takes functions only inside a namespace.
const NAMESPACE: &str = "desktop";
const PATIENCE: Duration = Duration::from_secs(300);
const EARLY: u64 = 300;
const SIGN_IN: &str = "Sign in with ChatGPT in Settings.";

/// A refresh token works once: two renewals at the same time would end the session.
static ONE_AT_A_TIME: Mutex<()> = Mutex::const_new(());
static MODELS: RwLock<Vec<(String, String)>> = RwLock::new(Vec::new());

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Account {
    host: String,
    client: String,
    subject: String,
    email: String,
    /// The plan was refused before: OpenAI must ask again.
    ask_again: bool,
    access: String,
    refresh: String,
    until: u64,
}

fn account() -> Account {
    secrets::cached(SLOT).and_then(|raw| serde_json::from_str(&raw).ok()).unwrap_or_default()
}

async fn keep(account: &Account) -> Result<(), String> {
    let raw = serde_json::to_string(account).map_err(|e| e.to_string())?;
    secrets::save(SLOT, "ChatGPT", &raw).await
}

/// Whether requests can go to the plan, and the e-mail of the last account.
pub fn who() -> (bool, String) {
    let a = account();
    (!a.refresh.is_empty(), a.email)
}

/// Name and label of the models of this account; empty until they were asked for.
pub fn models() -> Vec<(String, String)> {
    MODELS.read().map(|m| m.clone()).unwrap_or_default()
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn random() -> Result<String, String> {
    let mut bytes = [0u8; 32];
    ring::rand::SystemRandom::new().fill(&mut bytes).map_err(|_| "Could not make a random number.")?;
    Ok(BASE64.encode(bytes))
}

struct Refusal {
    status: u16,
    code: String,
}

impl Refusal {
    fn ends_session(&self) -> bool {
        ["invalid_grant", "invalid_refresh_token", "token_expired", "refresh_token_expired", "refresh_token_invalidated", "refresh_token_reused"]
            .contains(&self.code.as_str())
    }
}

#[derive(Clone)]
pub struct Plan {
    http: reqwest::Client,
    auth: String,
    api: String,
}

impl Plan {
    pub fn new(http: reqwest::Client) -> Self {
        Self { http, auth: ISSUER.into(), api: RESOURCE.into() }
    }

    async fn token(&self, form: &[(&str, &str)]) -> Result<Value, Refusal> {
        let lost = |_| Refusal { status: 0, code: String::new() };
        let url = format!("{}/api/accounts/oauth/token", self.auth);
        let answer = self.http.post(url).timeout(Duration::from_secs(30)).form(form).send().await.map_err(lost)?;
        let status = answer.status().as_u16();
        let body: Value = answer.json().await.unwrap_or_default();
        if status == 200 && body["access_token"].is_string() {
            return Ok(body);
        }
        let code = body["error"].as_str().or(body["error"]["code"].as_str()).unwrap_or("").to_owned();
        Err(Refusal { status, code })
    }

    // MARK: Signing in

    /// Opens the browser, waits for it to come back and keeps the account. Returns its e-mail.
    pub async fn sign_in(&self, other_account: bool, browse: impl FnOnce(&str) -> std::io::Result<()>) -> Result<String, String> {
        secrets::load(SLOT).await;
        let mut a = account();
        if a.host.is_empty() {
            a.host = format!("urn:uuid:{}", uuid::Uuid::new_v4());
        }
        if other_account {
            a = Account { host: a.host, ..Account::default() };
        }
        let (state, nonce, verifier) = (random()?, random()?, random()?);
        let challenge = BASE64.encode(digest::digest(&digest::SHA256, verifier.as_bytes()));
        let listener = TcpListener::bind("127.0.0.1:0").await.map_err(|e| format!("Cannot wait for the browser to come back: {e}"))?;
        let back = format!("http://{}{CALLBACK}", listener.local_addr().map_err(|e| e.to_string())?);

        let known = !a.client.is_empty();
        let mut url = url::Url::parse(&format!("{}/api/accounts/authorize", self.auth)).map_err(|e| e.to_string())?;
        {
            let mut query = url.query_pairs_mut();
            query.extend_pairs([
                ("client_id", if known { a.client.as_str() } else { NEW_CLIENT }),
                ("ext_agent_host_id", &a.host),
                ("response_type", "code"),
                ("redirect_uri", &back),
                ("scope", SCOPE),
                ("resource", RESOURCE),
                ("state", &state),
                ("nonce", &nonce),
                ("code_challenge_method", "S256"),
                ("code_challenge", &challenge),
            ]);
            if !known {
                query.append_pair("agent_name_hint", "Skydive Linux");
            } else {
                query.append_pair("login_hint", &a.email);
                if a.ask_again {
                    query.append_pair("prompt", "consent");
                }
            }
        }
        browse(url.as_str()).map_err(|e| format!("Could not open the browser: {e}"))?;
        let answer = tokio::time::timeout(PATIENCE, came_back(listener, &state))
            .await
            .map_err(|_| "The sign-in was not finished in 5 minutes. Try again.")??;

        const WRONG: &str = "The sign-in answer failed the security check. Try again.";
        let field = |name: &str| answer.get(name).map_or("", String::as_str);
        if !["", ISSUER].contains(&field("iss")) {
            return Err(WRONG.into());
        }
        if field("error") == "access_denied" {
            if known {
                a.ask_again = true;
                keep(&a).await?;
            }
            return Err("ChatGPT'de izin verilmedi.".into());
        }
        let client = match (known, field("client_id")) {
            (true, "") => a.client.clone(),
            (true, given) if given == a.client => given.to_owned(),
            (false, given) if !["", NEW_CLIENT].contains(&given) => given.to_owned(),
            _ => return Err(WRONG.into()),
        };
        if field("code").is_empty() {
            return Err(WRONG.into());
        }
        let reply = self
            .token(&[
                ("grant_type", "authorization_code"),
                ("client_id", &client),
                ("code", field("code")),
                ("code_verifier", &verifier),
                ("redirect_uri", &back),
                ("resource", RESOURCE),
            ])
            .await
            .map_err(|r| format!("ChatGPT did not finish the sign-in ({} {}). Try again.", r.status, r.code))?;

        let keys: Value = async { self.http.get(format!("{}/.well-known/jwks.json", self.auth)).send().await?.json().await }
            .await
            .map_err(|_: reqwest::Error| "Could not get the signing keys of OpenAI. Try again.")?;
        let (subject, email) = verified(reply["id_token"].as_str().unwrap_or(""), &keys, &client, &nonce, now()).ok_or(WRONG)?;
        if !a.subject.is_empty() && a.subject != subject {
            self.revoke(reply["refresh_token"].as_str().unwrap_or(""), &client).await;
            return Err("You signed in with another ChatGPT account. To change accounts, choose “Another account”.".into());
        }
        a = Account { client, subject, email, ask_again: !allows_plan(&reply), ..a };
        if a.ask_again {
            keep(&a).await?;
            return Err("Signed in, but using the ChatGPT plan was not allowed.".into());
        }
        let _one = ONE_AT_A_TIME.lock().await;
        renewed(&mut a, &reply);
        if a.refresh.is_empty() {
            return Err(WRONG.into());
        }
        keep(&a).await?;
        Ok(a.email)
    }

    /// Forgets the tokens here, then at OpenAI. False when OpenAI did not confirm it.
    pub async fn sign_out(&self) -> Result<bool, String> {
        let _one = ONE_AT_A_TIME.lock().await;
        let a = account();
        keep(&Account { access: String::new(), refresh: String::new(), until: 0, ..a.clone() }).await?;
        if let Ok(mut models) = MODELS.write() {
            models.clear();
        }
        Ok(a.refresh.is_empty() || self.revoke(&a.refresh, &a.client).await)
    }

    async fn revoke(&self, refresh: &str, client: &str) -> bool {
        let form = [("token", refresh), ("token_type_hint", "refresh_token"), ("client_id", client)];
        for wait in [1, 2, 0] {
            let url = format!("{}/api/accounts/oauth/revoke", self.auth);
            match self.http.post(url).timeout(Duration::from_secs(15)).form(&form).send().await {
                Ok(answer) if answer.status().as_u16() < 500 => return answer.status().is_success(),
                _ => tokio::time::sleep(Duration::from_secs(wait)).await,
            }
        }
        false
    }

    // MARK: Using it

    /// A token that works now. `refused` is one that OpenAI did not take.
    async fn access(&self, refused: Option<&str>) -> Result<String, String> {
        secrets::load(SLOT).await;
        let plan = self.clone();
        let refused = refused.map(str::to_owned);
        // By itself: stopping between the renewal and the keyring would lose the new token.
        let renewal = tokio::spawn(async move {
            let _one = ONE_AT_A_TIME.lock().await;
            let mut a = account();
            if a.refresh.is_empty() {
                return Err(SIGN_IN.to_owned());
            }
            let was_refused = refused.as_ref() == Some(&a.access);
            if !was_refused && a.until > now() + EARLY {
                return Ok(a.access);
            }
            let form = [("grant_type", "refresh_token"), ("client_id", &a.client), ("refresh_token", &a.refresh), ("resource", RESOURCE)];
            match plan.token(&form).await {
                Ok(reply) => {
                    renewed(&mut a, &reply);
                    // The keyring may be locked: until it closes, the program still knows it.
                    let _ = keep(&a).await;
                    Ok(a.access)
                }
                Err(refusal) if refusal.ends_session() => {
                    let _ = keep(&Account { access: String::new(), refresh: String::new(), until: 0, ..a }).await;
                    Err(format!("ChatGPT oturumu sona erdi. {SIGN_IN}"))
                }
                Err(_) if !was_refused && a.until > now() => Ok(a.access),
                Err(refusal) => Err(format!("ChatGPT oturumu yenilenemedi ({} {}). Biraz sonra yeniden deneyin.", refusal.status, refusal.code)),
            }
        });
        renewal.await.map_err(|e| e.to_string())?
    }

    /// Sends it, once more with a new token when the first is not taken.
    async fn send(&self, make: impl Fn() -> reqwest::RequestBuilder) -> Result<String, String> {
        let mut refused = None;
        loop {
            let access = self.access(refused.as_deref()).await?;
            let answer = make().bearer_auth(&access).send().await.map_err(|e| redact::scrub(&format!("Could not connect to ChatGPT: {e}")))?;
            let status = answer.status().as_u16();
            let body = answer.text().await.map_err(|e| redact::scrub(&format!("The answer was cut off: {e}")))?;
            match status {
                200 => return Ok(body),
                401 if refused.is_none() => refused = Some(access),
                _ => return Err(explained(status, &serde_json::from_str(&body).unwrap_or_default())),
            }
        }
    }

    pub async fn load_models(&self) -> Result<(), String> {
        let body: Value = serde_json::from_str(&self.send(|| self.http.get(format!("{}/models", self.api))).await?).unwrap_or_default();
        let shown = body["models"].as_array().into_iter().flatten().filter(|m| m["visibility"] == "list");
        let found: Vec<_> = shown.filter_map(|m| Some((m["slug"].as_str()?.to_owned(), m["display_name"].as_str().or(m["slug"].as_str())?.to_owned()))).collect();
        if let Ok(mut models) = MODELS.write() {
            *models = found;
        }
        Ok(())
    }

    pub async fn chat(&self, cfg: &Config, messages: &[Message], tools: &[ToolDef]) -> Result<LlmResponse, String> {
        let payload = payload(&cfg.wire_model(), messages, tools);
        answered(&self.send(|| self.http.post(format!("{}/responses", self.api)).json(&payload)).await?)
    }
}

fn allows_plan(reply: &Value) -> bool {
    // Left out, it is all that was asked for.
    reply["scope"].as_str().is_none_or(|s| s.split(' ').any(|s| s == PLAN))
}

fn renewed(a: &mut Account, reply: &Value) {
    a.access = reply["access_token"].as_str().unwrap_or("").to_owned();
    if let Some(refresh) = reply["refresh_token"].as_str() {
        a.refresh = refresh.to_owned();
    }
    a.until = now() + reply["expires_in"].as_u64().unwrap_or(3600);
}

/// What the browser brings back. Anybody can knock on this port: whoever does not know `state` is not listened to.
async fn came_back(listener: TcpListener, state: &str) -> Result<HashMap<String, String>, String> {
    let (found, mut answers) = mpsc::channel(1);
    // A browser opens connections it does not use: none of them may hold up the others.
    let mut visits = tokio::task::JoinSet::new();
    loop {
        tokio::select! {
            Some(answer) = answers.recv() => return Ok(answer),
            visit = listener.accept() => {
                let (stream, _) = visit.map_err(|e| e.to_string())?;
                let (found, state) = (found.clone(), state.to_owned());
                visits.spawn(async move {
                    if let Ok(Some(answer)) = tokio::time::timeout(Duration::from_secs(20), visited(stream, &state)).await {
                        let _ = found.send(answer).await;
                    }
                });
            }
        }
    }
}

async fn visited(mut stream: TcpStream, state: &str) -> Option<HashMap<String, String>> {
    let mut head = Vec::new();
    while !head.windows(4).any(|w| w == b"\r\n\r\n") {
        if head.len() > 32_768 || stream.read_buf(&mut head).await.ok()? == 0 {
            return None;
        }
    }
    let head = String::from_utf8_lossy(&head);
    let target = head.strip_prefix("GET ")?.split(' ').next()?;
    let url = url::Url::parse("http://127.0.0.1").ok()?.join(target).ok()?;
    let states: Vec<_> = url.query_pairs().filter(|(k, _)| k == "state").collect();
    let ours = url.path() == CALLBACK && states.len() == 1 && states[0].1 == state;
    let (status, text) = if ours { ("200 OK", "You can go back to Skydive Linux.") } else { ("400 Bad Request", "") };
    let page = format!("<!DOCTYPE html><meta charset=utf-8><meta name=color-scheme content='light dark'><title>Skydive Linux</title><p style='font:20px system-ui;text-align:center;margin-top:30vh'>{text}</p>");
    let reply = format!("HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\n\r\n{page}", page.len());
    let _ = stream.write_all(reply.as_bytes()).await;
    let _ = stream.shutdown().await;
    ours.then(|| url.query_pairs().into_owned().collect())
}

/// Who the ID token names, when OpenAI signed it for this program and this attempt.
fn verified(token: &str, keys: &Value, client: &str, nonce: &str, now: u64) -> Option<(String, String)> {
    let (signed, signature) = token.rsplit_once('.')?;
    let (header, claims) = signed.split_once('.')?;
    let open = |part: &str| serde_json::from_slice::<Value>(&BASE64.decode(part).ok()?).ok();
    let (header, claims) = (open(header)?, open(claims)?);
    let key = keys["keys"].as_array()?.iter().find(|k| k["kid"].is_string() && k["kid"] == header["kid"] && k["kty"] == "RSA")?;
    let number = |name: &str| BASE64.decode(key[name].as_str()?).ok();
    let key = signature::RsaPublicKeyComponents { n: number("n")?, e: number("e")? };
    if header["alg"] != "RS256" {
        return None;
    }
    key.verify(&signature::RSA_PKCS1_2048_8192_SHA256, signed.as_bytes(), &BASE64.decode(signature).ok()?).ok()?;
    let for_us = match &claims["aud"] {
        Value::Array(all) => all.len() == 1 && all[0] == client,
        one => one == client,
    };
    let in_time = claims["exp"].as_u64()? + 60 > now && claims["iat"].as_u64()? < now + 60;
    if claims["iss"] != ISSUER || !for_us || !in_time || claims["nonce"] != nonce {
        return None;
    }
    let subject = claims["sub"].as_str().filter(|s| !s.is_empty())?;
    Some((subject.to_owned(), claims["email"].as_str().unwrap_or("").to_owned()))
}

fn payload(model: &str, messages: &[Message], tools: &[ToolDef]) -> Value {
    let shown = |parts: &[ContentPart]| -> Vec<Value> {
        parts
            .iter()
            .filter_map(|part| match part {
                ContentPart::Text(text) => Some(json!({"type": "input_text", "text": redact::scrub(text)})),
                ContentPart::ImageJpeg(picture) => Some(json!({"type": "input_image", "image_url": format!("data:image/jpeg;base64,{picture}")})),
                // The plan takes no sound.
                ContentPart::InputAudioWav(_) => None,
            })
            .collect()
    };
    let mut instructions = Vec::new();
    let mut input = Vec::new();
    for message in messages {
        match message.role {
            Role::System => instructions.push(message.text_joined()),
            Role::User => input.push(json!({"role": "user", "content": shown(&message.parts)})),
            Role::Assistant => {
                let text = message.text_joined();
                if !text.is_empty() {
                    input.push(json!({"role": "assistant", "content": [{"type": "output_text", "text": text}]}));
                }
                input.extend(message.tool_calls.iter().map(|call| {
                    json!({"type": "function_call", "call_id": call.id, "namespace": NAMESPACE, "name": call.name, "arguments": call.arguments.to_string()})
                }));
            }
            Role::Tool => input.push(json!({"type": "function_call_output", "call_id": message.tool_call_id, "output": shown(&message.parts)})),
        }
    }
    let mut payload = json!({
        "model": model,
        "instructions": instructions.join("\n"),
        "input": input,
        "store": false,
        "stream": true,
        // Each step waits for it.
        "reasoning": {"effort": "low"},
    });
    if !tools.is_empty() {
        let functions: Vec<_> = tools
            .iter()
            .map(|t| json!({"type": "function", "name": t.name, "description": t.description, "parameters": t.parameters, "strict": false}))
            .collect();
        payload["tools"] = json!([{"type": "namespace", "name": NAMESPACE, "description": "See and use the desktop of the person.", "tools": functions}]);
    }
    payload
}

/// Reads the events; without `response.completed` there is no whole answer.
fn answered(events: &str) -> Result<LlmResponse, String> {
    let mut text = String::new();
    let mut tool_calls = Vec::new();
    for event in events.lines().filter_map(|l| serde_json::from_str::<Value>(l.strip_prefix("data:")?.trim()).ok()) {
        let item = &event["item"];
        match (event["type"].as_str().unwrap_or(""), item["type"].as_str()) {
            ("response.output_item.done", Some("message")) => {
                for part in item["content"].as_array().into_iter().flatten() {
                    text += part["text"].as_str().or(part["refusal"].as_str()).unwrap_or("");
                }
            }
            ("response.output_item.done", Some("function_call")) => {
                let name = item["name"].as_str().unwrap_or("");
                tool_calls.push(ToolCall {
                    id: item["call_id"].as_str().unwrap_or("").to_owned(),
                    name: name.rsplit('.').next().unwrap_or(name).to_owned(),
                    arguments: item["arguments"].as_str().and_then(|a| serde_json::from_str(a).ok()).unwrap_or_else(|| json!({})),
                });
            }
            ("response.completed", _) => return Ok(LlmResponse { text: redact::scrub(text.trim()), tool_calls }),
            ("response.failed", _) => return Err(explained(200, &event["response"])),
            ("error", _) if event["error"].is_object() => return Err(explained(200, &event)),
            ("error", _) => return Err(explained(200, &json!({"error": event}))),
            ("response.incomplete", _) => break,
            _ => {}
        }
    }
    Err("The answer was cut off. Try again.".into())
}

fn explained(status: u16, body: &Value) -> String {
    let code = body["error"]["code"].as_str().unwrap_or("");
    let detail = body["error"]["message"].as_str().or(body["detail"].as_str()).unwrap_or(code);
    match (code, status) {
        ("subscription_sharing_usage_limit_exceeded", _) | (_, 429) => "The limit of your ChatGPT plan or of this app is reached: chatgpt.com/settings/usage".into(),
        ("subscription_sharing_user_not_eligible", _) => "This ChatGPT account cannot use its plan in apps.".into(),
        ("subscription_sharing_usage_unavailable" | "subscription_sharing_user_unavailable", _) | (_, 503) => "The ChatGPT plan cannot be reached now. Try again in a while.".into(),
        (_, 401) => format!("ChatGPT oturumu kabul edilmedi. {SIGN_IN}"),
        _ => redact::scrub(&format!("ChatGPT error ({status}): {detail}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Signed once with a key that was thrown away: valid from 1000 to 4600 for "oaiapp_test" and the nonce "once".
    const TOKEN: &str = "eyJhbGciOiAiUlMyNTYiLCAia2lkIjogInRlc3QifQ.eyJpc3MiOiAiaHR0cHM6Ly9hdXRoLm9wZW5haS5jb20iLCAiYXVkIjogIm9haWFwcF90ZXN0IiwgInN1YiI6ICJ1c2VyLTEiLCAiZW1haWwiOiAic29tZW9uZUBleGFtcGxlLmNvbSIsICJub25jZSI6ICJvbmNlIiwgImlhdCI6IDEwMDAsICJleHAiOiA0NjAwfQ.Fd9XMMnW224_yv7SDVJCjnBzhhVUXcgmt0T7SJhbH65ZjhUXsVWaacgdJ1ESVMAvD-RVHgfw7hij4P2oPfqetdG72So0-AlDR1_G858f0pa5SyPg_Ql5B8F6CuoyYorI-KB-b5SE2CsKeR6t8cepEE6zKY7cVhyPfcKQ2sGGU55EJq5y_oe4ZaL80l31ztj8LzNcNMtiosV8omAZ9mpth8TqVwhYeyPSY_4aNJTU4LgcBOq_3BOUflw4MedayNlhAjqBnLDVAsjS5p2o6VCSMh_PDRdpdvxeuUtem0z3aKur_uuug4DjArMRRVSs1UeNSMKKiY-bDkkzgFIiCyKN7g";
    const MODULUS: &str = "iNtjuR0_ROmnb78Az8lZrNE7Z3mtSpO6KAhRrXw64yJiOmUKppPpxrlqyE7o0KeJdY_iKXFmjfw2pF2uBvA2L7U7T6IQF5A0w_30SCcHadlBdZub-RGaBUQcF6yZRA3wQqsEwjbWL-0HNU4zTMko6zfSzF6MIvA71RmiLxGcz7UTWFFKqXzlGbIsl9QozLAWyWK6bD9EygXbw4iHbK7I6ii0VUYKdFSobJfkjsbdL0mbBnIizCGLkIobG0Lju4nHmnksDAvoi5rtma2RmGQvyEIBSNgWF-3bEGmixdiMDArNpN50ZY1jX_DkQh_Edr5-ntnJvmQFkVcO2kphtRhwWw";

    #[test]
    fn only_a_token_of_this_attempt_is_taken() {
        let keys = json!({"keys": [{"kid": "test", "kty": "RSA", "n": MODULUS, "e": "AQAB"}]});
        let ok = |token: &str, client, nonce, now| verified(token, &keys, client, nonce, now);
        assert_eq!(ok(TOKEN, "oaiapp_test", "once", 2000), Some(("user-1".into(), "someone@example.com".into())));
        assert_eq!(ok(TOKEN, "oaiapp_other", "once", 2000), None);
        assert_eq!(ok(TOKEN, "oaiapp_test", "twice", 2000), None);
        assert_eq!(ok(TOKEN, "oaiapp_test", "once", 5000), None);
        let (signed, signature) = TOKEN.rsplit_once('.').unwrap();
        let claims = json!({"iss": ISSUER, "aud": "oaiapp_test", "sub": "user-2", "nonce": "once", "iat": 1000, "exp": 4600});
        let forged = format!("{}.{}.{signature}", signed.split_once('.').unwrap().0, BASE64.encode(claims.to_string()));
        assert_eq!(ok(&forged, "oaiapp_test", "once", 2000), None);
    }

    #[test]
    fn asks_within_the_limits_of_the_plan() {
        let call = ToolCall { id: "c1".into(), name: "click".into(), arguments: json!({"x": 5}) };
        let messages = [
            Message::system("rules"),
            Message::user_parts(vec![ContentPart::Text("open".into()), ContentPart::InputAudioWav(vec![1])]),
            Message::assistant(String::new(), vec![call]),
            Message::tool_result("c1".into(), "done".into(), Some("AAAA".into())),
        ];
        let tools = [ToolDef { name: "click", description: "d", parameters: json!({"type": "object"}) }];
        let sent = payload("gpt-6-luna", &messages, &tools);
        assert_eq!((&sent["store"], &sent["stream"], &sent["instructions"]), (&json!(false), &json!(true), &json!("rules")));
        assert_eq!(sent["input"][0]["content"].as_array().unwrap().len(), 1);
        assert_eq!(sent["input"][1], json!({"type": "function_call", "call_id": "c1", "namespace": "desktop", "name": "click", "arguments": "{\"x\":5}"}));
        assert_eq!(sent["input"][2]["output"][1]["type"], "input_image");
        assert_eq!((&sent["tools"][0]["type"], &sent["tools"][0]["tools"][0]["name"]), (&json!("namespace"), &json!("click")));
    }

    #[test]
    fn an_answer_counts_only_when_it_is_whole() {
        let call = r#"data: {"type":"response.output_item.done","item":{"type":"function_call","call_id":"c1","namespace":"desktop","name":"click","arguments":"{\"x\":5}"}}"#;
        let text = r#"data: {"type":"response.output_item.done","item":{"type":"message","content":[{"type":"output_text","text":"Done"}]}}"#;
        let end = r#"data: {"type":"response.completed","response":{}}"#;
        let whole = answered(&format!("event: a\n{text}\n\nevent: b\n{call}\n\n{end}\n\n")).unwrap();
        assert_eq!((whole.text.as_str(), whole.tool_calls[0].name.as_str(), &whole.tool_calls[0].arguments["x"]), ("Done", "click", &json!(5)));
        assert!(answered(text).is_err());
        let limit = r#"data: {"type":"response.failed","response":{"error":{"code":"subscription_sharing_usage_limit_exceeded"}}}"#;
        assert!(answered(limit).unwrap_err().contains("settings/usage"));
    }

    /// Against a server that plays OpenAI.
    #[tokio::test]
    async fn a_refused_token_is_renewed_once() {
        let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = format!("http://{}", server.local_addr().unwrap());
        let (seen, mut asked) = mpsc::unbounded_channel::<String>();
        tokio::spawn(async move {
            loop {
                let (mut stream, _) = server.accept().await.unwrap();
                let mut raw = Vec::new();
                let body_at = loop {
                    stream.read_buf(&mut raw).await.unwrap();
                    if let Some(i) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                        break i + 4;
                    }
                };
                let head = String::from_utf8_lossy(&raw[..body_at]).to_lowercase();
                let length = head.lines().find_map(|l| l.strip_prefix("content-length: ")).map_or(0, |l| l.trim().parse::<usize>().unwrap());
                while raw.len() < body_at + length {
                    stream.read_buf(&mut raw).await.unwrap();
                }
                let body = String::from_utf8_lossy(&raw[body_at..]).into_owned();
                let path = head.split(' ').nth(1).unwrap().to_owned();
                let (status, answer) = match path.as_str() {
                    "/api/accounts/oauth/token" => (200, json!({"access_token": "new", "refresh_token": "r2", "expires_in": 3600, "scope": SCOPE}).to_string()),
                    "/v1/models" => (200, json!({"models": [{"slug": "m1", "display_name": "M1", "visibility": "list"}, {"slug": "m2", "visibility": "hide"}]}).to_string()),
                    "/v1/responses" if head.contains("bearer old") => (401, json!({"detail": "no"}).to_string()),
                    "/v1/responses" => (200, "data: {\"type\":\"response.output_item.done\",\"item\":{\"type\":\"message\",\"content\":[{\"text\":\"ok\"}]}}\n\ndata: {\"type\":\"response.completed\"}\n\n".into()),
                    _ => (200, String::new()),
                };
                seen.send(format!("{path} {body}")).unwrap();
                let reply = format!("HTTP/1.1 {status} X\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{answer}", answer.len());
                stream.write_all(reply.as_bytes()).await.unwrap();
            }
        });
        let plan = Plan { http: reqwest::Client::new(), auth: at.clone(), api: format!("{at}/v1") };
        let old = Account { client: "c".into(), access: "old".into(), refresh: "r1".into(), until: now() + 3600, ..Account::default() };
        // There may be no keyring here: what counts is what the program remembers.
        secrets::remember(SLOT, Some(serde_json::to_string(&old).unwrap()));

        let cfg = Config { provider: crate::config::Provider::ChatGpt, ..Config::default() };
        let answer = plan.chat(&cfg, &[Message::user_text("hi")], &[]).await.unwrap();
        assert_eq!(answer.text, "ok");
        assert!(asked.recv().await.unwrap().starts_with("/v1/responses"));
        let renewal = asked.recv().await.unwrap();
        assert!(renewal.contains("grant_type=refresh_token") && renewal.contains("refresh_token=r1"), "{renewal}");
        assert!(asked.recv().await.unwrap().starts_with("/v1/responses"));
        assert_eq!((account().access, account().refresh), ("new".into(), "r2".into()));

        plan.load_models().await.unwrap();
        assert_eq!(models(), [("m1".to_owned(), "M1".to_owned())]);
    }

    #[tokio::test]
    async fn only_who_knows_the_state_is_listened_to() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = format!("http://{}{CALLBACK}", listener.local_addr().unwrap());
        // One that connects and says nothing holds up nobody.
        let _silent = TcpStream::connect(listener.local_addr().unwrap()).await.unwrap();
        let waiting = tokio::spawn(async move { came_back(listener, "ours").await });
        assert_eq!(reqwest::get(format!("{at}?state=theirs&code=x")).await.unwrap().status(), 400);
        assert_eq!(reqwest::get(format!("{at}?state=ours&code=a%20b")).await.unwrap().status(), 200);
        assert_eq!(waiting.await.unwrap().unwrap()["code"], "a b");
    }
}
