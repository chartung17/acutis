//! Google sign-in for desktop apps: the system browser, PKCE, and a loopback redirect (RFC 8252).
//!
//! Only the refresh token is kept, in the OS keychain. Access tokens stay in memory.

use std::collections::VecDeque;
use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use rand::RngCore;
use serde::Deserialize;
use tauri::Url;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::{AbortHandle, JoinSet};

use super::net::TlsSettings;
use crate::error::{blocking, AppError, AppResult};

const MAIL_SCOPE: &str = "https://mail.google.com/";
/// How long the user has to finish in the browser.
const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const HTTP_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_REQUEST_LINE: u64 = 16 * 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_REQUESTS: usize = 32;

/// The app's own Google registration. For desktop apps the "secret" isn't confidential, which is
/// why PKCE protects the exchange.
#[derive(Clone)]
pub struct GoogleClient {
    pub id: String,
    pub secret: String,
    pub endpoints: Endpoints,
}

#[derive(Clone)]
pub struct Endpoints {
    pub authorize: String,
    pub token: String,
}

impl GoogleClient {
    /// Uses the client this build was made with, or one set in the environment. `None` means
    /// Google sign-in is unavailable and app passwords are the only option.
    pub fn configured() -> Option<Self> {
        let setting = |name: &str, built_in: Option<&str>| {
            std::env::var(name)
                .ok()
                .or_else(|| built_in.map(str::to_string))
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        };
        Some(Self {
            id: setting(
                "ACUTIS_GOOGLE_CLIENT_ID",
                option_env!("ACUTIS_GOOGLE_CLIENT_ID"),
            )?,
            secret: setting(
                "ACUTIS_GOOGLE_CLIENT_SECRET",
                option_env!("ACUTIS_GOOGLE_CLIENT_SECRET"),
            )?,
            endpoints: Endpoints {
                authorize: "https://accounts.google.com/o/oauth2/v2/auth".to_string(),
                token: "https://oauth2.googleapis.com/token".to_string(),
            },
        })
    }
}

/// Deliberately has no `Debug`.
pub struct AccessToken {
    pub token: String,
    pub expires_in: Duration,
}

/// Deliberately has no `Debug`.
pub struct SignIn {
    pub email: String,
    pub refresh_token: String,
    pub access: AccessToken,
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    expires_in: u64,
    refresh_token: Option<String>,
    scope: Option<String>,
    id_token: Option<String>,
}

#[derive(Deserialize)]
struct TokenError {
    error: String,
}

#[derive(Deserialize)]
struct IdClaims {
    aud: String,
    email: String,
}

fn http(tls: &TlsSettings) -> AppResult<reqwest::Client> {
    reqwest::Client::builder()
        .tls_backend_preconfigured(tls.config.as_ref().clone())
        // Tests use a local server.
        .https_only(!cfg!(test))
        .redirect(reqwest::redirect::Policy::none())
        .timeout(HTTP_TIMEOUT)
        .build()
        .map_err(network)
}

fn network(e: reqwest::Error) -> AppError {
    // URLs are left out of errors, as they can carry tokens.
    AppError::Network(format!("Google: {}", e.without_url()))
}

fn random_token() -> String {
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

fn challenge(verifier: &str) -> String {
    let hash = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, verifier.as_bytes());
    URL_SAFE_NO_PAD.encode(hash.as_ref())
}

/// Runs the whole sign-in. `open` shows a URL in the system browser and may block.
pub async fn sign_in(
    client: &GoogleClient,
    tls: &TlsSettings,
    login_hint: Option<&str>,
    open: impl FnOnce(&str) -> AppResult<()> + Send + 'static,
) -> AppResult<SignIn> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let redirect = format!("http://127.0.0.1:{}", listener.local_addr()?.port());
    let (state, verifier) = (random_token(), random_token());

    let mut params = vec![
        ("client_id", client.id.as_str()),
        ("redirect_uri", &redirect),
        ("response_type", "code"),
        ("scope", "https://mail.google.com/ openid email"),
        ("code_challenge_method", "S256"),
        ("state", &state),
        ("access_type", "offline"),
        // Google only returns a refresh token when it asks for consent.
        ("prompt", "consent"),
    ];
    let code_challenge = challenge(&verifier);
    params.push(("code_challenge", &code_challenge));
    if let Some(hint) = login_hint {
        params.push(("login_hint", hint));
    }
    let url = Url::parse_with_params(&client.endpoints.authorize, &params)
        .map_err(|e| AppError::InvalidInput(e.to_string()))?
        .to_string();

    let opening = blocking(move || open(&url));
    let waiting = tokio::time::timeout(SIGN_IN_TIMEOUT, wait_for_code(&listener, &state));
    tokio::pin!(opening, waiting);
    let mut opened = false;
    let code = loop {
        tokio::select! {
            // The launcher can keep running as long as the browser does.
            result = &mut opening, if !opened => { result?; opened = true; }
            code = &mut waiting => break code.map_err(|_| {
                AppError::Auth("Google sign-in took too long. Try again".to_string())
            })??,
        }
    };

    let mut form = vec![
        ("grant_type", "authorization_code"),
        ("code", &code),
        ("code_verifier", &verifier),
        ("redirect_uri", &redirect),
    ];
    let response = request_token(client, tls, &mut form).await?;

    // Google lets people untick individual permissions.
    let granted = response.scope.unwrap_or_default();
    if !granted.split(' ').any(|s| s == MAIL_SCOPE) {
        return Err(AppError::Auth(
            "access to Gmail was not granted. Try again and allow it".to_string(),
        ));
    }
    let missing = |what: &str| AppError::Auth(format!("Google did not return {what}"));
    let claims = id_claims(&response.id_token.ok_or_else(|| missing("an identity"))?)
        .filter(|c| c.aud == client.id && c.email.contains('@'))
        .ok_or_else(|| missing("a valid identity"))?;
    Ok(SignIn {
        email: claims.email,
        refresh_token: response
            .refresh_token
            .ok_or_else(|| missing("a refresh token"))?,
        access: AccessToken {
            token: response.access_token,
            expires_in: Duration::from_secs(response.expires_in),
        },
    })
}

/// Gets a new access token. Fails with `Auth` if the user must sign in again.
pub async fn refresh(
    client: &GoogleClient,
    tls: &TlsSettings,
    refresh_token: &str,
) -> AppResult<AccessToken> {
    let mut form = vec![
        ("grant_type", "refresh_token"),
        ("refresh_token", refresh_token),
    ];
    let response = request_token(client, tls, &mut form).await?;
    Ok(AccessToken {
        token: response.access_token,
        expires_in: Duration::from_secs(response.expires_in),
    })
}

async fn request_token<'a>(
    client: &'a GoogleClient,
    tls: &TlsSettings,
    form: &mut Vec<(&'a str, &'a str)>,
) -> AppResult<TokenResponse> {
    form.push(("client_id", &client.id));
    form.push(("client_secret", &client.secret));
    let response = http(tls)?
        .post(&client.endpoints.token)
        .form(form)
        .send()
        .await
        .map_err(network)?;
    let status = response.status();
    if status.is_success() {
        return response.json().await.map_err(network);
    }
    let error = response
        .json::<TokenError>()
        .await
        .map(|e| e.error)
        .unwrap_or_default();
    Err(match error.as_str() {
        "invalid_grant" => AppError::Auth("Google access expired or was removed".to_string()),
        "invalid_client" | "unauthorized_client" => {
            AppError::Auth("Google rejected this app's client ID".to_string())
        }
        _ => AppError::Network(format!("Google answered with {status} {error}")),
    })
}

/// Reads the claims without checking the signature, which OpenID Connect permits for a token
/// received directly from the issuer over TLS.
fn id_claims(id_token: &str) -> Option<IdClaims> {
    let payload = id_token.split('.').nth(1)?;
    serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload).ok()?).ok()
}

/// Accepts connections until the browser comes back with our `state`. Handles them side by side:
/// browsers open spare ones and may never use them, and other programs can connect too.
async fn wait_for_code(listener: &TcpListener, state: &str) -> AppResult<String> {
    // Stops the rest when dropped.
    let mut requests = JoinSet::new();
    let mut running: VecDeque<AbortHandle> = VecDeque::new();
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let (stream, _) = accepted?;
                let state = state.to_string();
                running.push_back(requests.spawn(async move {
                    let handled = handle_redirect(stream, &state);
                    tokio::time::timeout(REQUEST_TIMEOUT, handled).await.ok().flatten()
                }));
                running.retain(|request| !request.is_finished());
                // The browser sends its request at once, so the oldest is a spare one.
                if running.len() > MAX_REQUESTS {
                    running.pop_front().inspect(AbortHandle::abort);
                }
            }
            Some(finished) = requests.join_next() => {
                if let Ok(Some(result)) = finished {
                    return result;
                }
            }
        }
    }
}

/// `None` means the request wasn't the redirect.
async fn handle_redirect(stream: TcpStream, state: &str) -> Option<AppResult<String>> {
    let mut stream = BufReader::new(stream);
    let mut line = String::new();
    (&mut stream)
        .take(MAX_REQUEST_LINE)
        .read_line(&mut line)
        .await
        .ok()?;
    let result = parse_redirect(&line, state);
    let (status, text) = match &result {
        Some(Ok(_)) => ("200 OK", "Signed in. You can close this tab and return to Acutis Mail."),
        Some(Err(_)) => ("200 OK", "Sign-in was not completed. Return to Acutis Mail to try again."),
        None => ("404 Not Found", "Not found"),
    };
    let body = format!(
        "<!DOCTYPE html><html><head><meta charset=\"utf-8\"><title>Acutis Mail</title></head>\
         <body style=\"font-family:sans-serif;margin:3rem\"><p>{text}</p></body></html>"
    );
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n\
         Referrer-Policy: no-referrer\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    // The rest of the request must be read, or closing could reset the connection before the
    // browser has shown the page.
    let mut header = String::new();
    while matches!((&mut stream).take(MAX_REQUEST_LINE).read_line(&mut header).await, Ok(n) if n > 2)
    {
        header.clear();
    }
    let _ = stream.write_all(response.as_bytes()).await;
    let _ = stream.shutdown().await;
    result
}

fn parse_redirect(request_line: &str, state: &str) -> Option<AppResult<String>> {
    let target = request_line.strip_prefix("GET ")?.split(' ').next()?;
    let url = Url::parse("http://127.0.0.1").ok()?.join(target).ok()?;
    let param = |name: &str| {
        url.query_pairs()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.into_owned())
    };
    // Anything on this computer can connect, so only our own request counts.
    if url.path() != "/" || param("state")? != state {
        return None;
    }
    if let Some(code) = param("code") {
        return Some(Ok(code));
    }
    Some(Err(AppError::Auth(match param("error")?.as_str() {
        "access_denied" => "access to Gmail was not granted".to_string(),
        _ => "Google could not complete the sign-in".to_string(),
    })))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    type Form = HashMap<String, String>;

    /// Pretends to be Google's token endpoint. `respond` maps a form to a status and JSON body.
    pub(crate) async fn fake_google(
        respond: impl Fn(&Form) -> (u16, String) + Send + Sync + 'static,
    ) -> (GoogleClient, Arc<Mutex<Vec<Form>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let forms = Arc::new(Mutex::new(Vec::new()));
        let log = forms.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let mut stream = BufReader::new(stream);
                let mut length = 0;
                loop {
                    let mut line = String::new();
                    stream.read_line(&mut line).await.unwrap();
                    if let Some(v) = line.to_lowercase().strip_prefix("content-length:") {
                        length = v.trim().parse().unwrap();
                    }
                    if line.trim().is_empty() {
                        break;
                    }
                }
                let mut body = vec![0; length];
                stream.read_exact(&mut body).await.unwrap();
                let query = String::from_utf8(body).unwrap();
                let form: Form = Url::parse(&format!("http://x/?{query}"))
                    .unwrap()
                    .query_pairs()
                    .into_owned()
                    .collect();
                let (status, json) = respond(&form);
                log.lock().unwrap().push(form);
                let reply = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{json}",
                    json.len()
                );
                stream.write_all(reply.as_bytes()).await.unwrap();
            }
        });
        let client = GoogleClient {
            id: "client".to_string(),
            secret: "not-a-secret".to_string(),
            endpoints: Endpoints {
                authorize: "https://accounts.example.com/auth".to_string(),
                token: format!("{base}/token"),
            },
        };
        (client, forms)
    }

    pub(crate) fn tokens(email: &str, scope: &str) -> String {
        let claims = URL_SAFE_NO_PAD.encode(format!(r#"{{"aud":"client","email":"{email}"}}"#));
        format!(
            r#"{{"access_token":"access-1","expires_in":3600,"refresh_token":"refresh-1","scope":"openid {scope}","id_token":"h.{claims}.s"}}"#
        )
    }

    /// A browser whose user immediately approves. Also sends requests that must be ignored.
    pub(crate) fn approving_browser(url: &str) -> AppResult<()> {
        let url = Url::parse(url).unwrap();
        let q: Form = url.query_pairs().into_owned().collect();
        assert_eq!(q["code_challenge_method"], "S256");
        let get = |target: String| {
            use std::io::{Read, Write};
            let addr = q["redirect_uri"].strip_prefix("http://").unwrap();
            assert!(addr.starts_with("127.0.0.1:"));
            let mut s = std::net::TcpStream::connect(addr).unwrap();
            write!(s, "GET {target} HTTP/1.1\r\nHost: {addr}\r\n\r\n").unwrap();
            let mut reply = String::new();
            s.read_to_string(&mut reply).unwrap();
            reply
        };
        assert!(get("/favicon.ico".to_string()).contains("404"));
        assert!(get("/?code=stolen&state=wrong".to_string()).contains("404"));
        // The challenge doubles as the code, so the token endpoint can check the verifier.
        let reply = get(format!(
            "/?state={}&code={}&scope=x",
            q["state"], q["code_challenge"]
        ));
        assert!(reply.contains("Signed in"), "{reply}");
        Ok(())
    }

    fn tls() -> TlsSettings {
        TlsSettings::new(Vec::new()).unwrap()
    }

    #[test]
    fn pkce_matches_the_rfc_7636_example() {
        assert_eq!(
            challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[tokio::test]
    async fn signs_in_through_the_browser() {
        let (client, forms) =
            fake_google(|_| (200, tokens("me@example.com", MAIL_SCOPE))).await;
        let result = sign_in(&client, &tls(), None, approving_browser).await;
        let result = result.unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(result.email, "me@example.com");
        assert_eq!(result.refresh_token, "refresh-1");
        let form = &forms.lock().unwrap()[0];
        assert_eq!(challenge(&form["code_verifier"]), form["code"]);
        assert!(form["redirect_uri"].starts_with("http://127.0.0.1:"));
    }

    #[tokio::test]
    async fn idle_connections_dont_hold_up_the_sign_in() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let browser = async {
            let mut idle = Vec::new();
            for _ in 0..MAX_REQUESTS * 3 {
                idle.push(TcpStream::connect(address).await.unwrap());
            }
            let mut stream = TcpStream::connect(address).await.unwrap();
            stream.write_all(b"GET /?code=c&state=s HTTP/1.1\r\n\r\n").await.unwrap();
            let mut reply = String::new();
            stream.read_to_string(&mut reply).await.unwrap();
            assert!(reply.contains("Signed in"), "{reply}");
            idle
        };
        let both = async { tokio::join!(wait_for_code(&listener, "s"), browser) };
        let (code, _) = tokio::time::timeout(REQUEST_TIMEOUT / 2, both).await.unwrap();
        assert_eq!(code.unwrap(), "c");
    }

    #[tokio::test]
    async fn missing_permission_and_refusal_are_reported() {
        let error = |result: AppResult<SignIn>| result.err().unwrap().to_string();
        let (client, _) = fake_google(|_| (200, tokens("me@example.com", "email"))).await;
        let err = error(sign_in(&client, &tls(), None, approving_browser).await);
        assert!(err.contains("not granted"), "{err}");

        let denied = parse_redirect("GET /?error=access_denied&state=s HTTP/1.1", "s");
        assert!(matches!(denied, Some(Err(AppError::Auth(_)))));
        assert!(parse_redirect("POST /?code=c&state=s HTTP/1.1", "s").is_none());

        let failing = |_: &str| Err(AppError::InvalidInput("no browser".to_string()));
        let err = error(sign_in(&client, &tls(), None, failing).await);
        assert!(err.contains("no browser"), "{err}");
    }

    #[tokio::test]
    async fn a_revoked_token_needs_a_new_sign_in_but_an_outage_does_not() {
        let (client, _) = fake_google(|form| match form["refresh_token"].as_str() {
            "revoked" => (400, r#"{"error":"invalid_grant"}"#.to_string()),
            _ => (503, "{}".to_string()),
        })
        .await;
        let err = |t: &'static str| {
            let client = client.clone();
            async move { refresh(&client, &tls(), t).await.err().unwrap() }
        };
        assert!(matches!(err("revoked").await, AppError::Auth(_)));
        assert!(matches!(err("fine").await, AppError::Network(_)));
    }
}
