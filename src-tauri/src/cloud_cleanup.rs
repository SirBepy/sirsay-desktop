//! Cloud cleanup: the opt-in alternative to the local cleanup model. The
//! dictated TEXT (never audio) goes to a hosted model with the user's own API
//! key. The key lives in the OS credential store and nowhere else: it is not a
//! field of `AppSettings`, so it can never reach `settings_store.json`, a log,
//! History or an export of the settings.

use crate::llm_client;
use crate::settings::{AppSettings, PostProcessApiFormat, PostProcessProvider};
use serde::{Deserialize, Serialize};
use specta::Type;
use std::sync::OnceLock;
use std::time::Duration;

/// How long the cloud gets before the local cleanup takes over.
pub const CLOUD_TIMEOUT: Duration = Duration::from_secs(15);

const ANTHROPIC_BASE_URL: &str = "https://api.anthropic.com/v1";

/// The credential-store entry's service name.
const KEY_SERVICE: &str = "SirSay Desktop cloud cleanup";

#[derive(Serialize, Deserialize, Debug, Clone, Copy, Default, PartialEq, Eq, Type)]
#[serde(rename_all = "snake_case")]
pub enum CloudCleanupProvider {
    #[default]
    Anthropic,
    /// Any endpoint that speaks OpenAI Chat Completions.
    OpenaiCompatible,
}

/// Why a cloud request produced no text. Carries no payload text, so it is
/// safe to log and to show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloudFailure {
    /// Off, or the endpoint or model is missing or not allowed.
    NotConfigured,
    /// The provider answered 401 or 403.
    KeyRejected,
    Timeout,
    Network,
    /// Any other HTTP status.
    Status(u16),
    /// The model answered with nothing.
    Empty,
}

/// Where the API key is kept. The OS credential store in the app, a map in
/// tests.
pub trait KeyStore: Send + Sync {
    fn get(&self) -> Result<Option<String>, String>;
    fn set(&self, key: &str) -> Result<(), String>;
    fn clear(&self) -> Result<(), String>;
}

/// One credential entry per app identifier, so a second SirSay with its own
/// identifier (a test build) never reads or overwrites the installed one's key.
static KEY_OWNER: OnceLock<String> = OnceLock::new();

pub fn init(app_identifier: &str) {
    let _ = KEY_OWNER.set(app_identifier.to_string());
}

pub struct OsKeyStore;

#[cfg(any(windows, target_os = "macos"))]
impl OsKeyStore {
    fn entry() -> Result<keyring::Entry, String> {
        let owner = KEY_OWNER.get().map(String::as_str).unwrap_or("default");
        keyring::Entry::new(KEY_SERVICE, owner).map_err(|e| e.to_string())
    }
}

#[cfg(any(windows, target_os = "macos"))]
impl KeyStore for OsKeyStore {
    fn get(&self) -> Result<Option<String>, String> {
        match Self::entry()?.get_password() {
            Ok(key) => Ok(Some(key)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    }

    fn set(&self, key: &str) -> Result<(), String> {
        Self::entry()?.set_password(key).map_err(|e| e.to_string())
    }

    fn clear(&self) -> Result<(), String> {
        match Self::entry()?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(e.to_string()),
        }
    }
}

/// Other platforms have no credential store wired in, so the feature cannot
/// hold a key there; a key is never kept anywhere less safe instead.
#[cfg(not(any(windows, target_os = "macos")))]
impl KeyStore for OsKeyStore {
    fn get(&self) -> Result<Option<String>, String> {
        Ok(None)
    }

    fn set(&self, _key: &str) -> Result<(), String> {
        Err("no secure credential store on this platform".to_string())
    }

    fn clear(&self) -> Result<(), String> {
        Ok(())
    }
}

/// The stored key, or `None` when none is saved or the store cannot be read.
/// Never `Some` for a blank key.
pub fn stored_key(keys: &dyn KeyStore) -> Option<String> {
    match keys.get() {
        Ok(key) => key.filter(|k| !k.trim().is_empty()),
        Err(e) => {
            log::warn!("Cloud cleanup key store could not be read: {e}");
            None
        }
    }
}

/// A plain-HTTP endpoint would send the key and the text unencrypted, so only
/// HTTPS, or HTTP to this machine (a local OpenAI-compatible server), passes.
fn endpoint_allowed(url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return false;
    };
    match parsed.scheme() {
        "https" => true,
        "http" => llm_client::is_loopback(url),
        _ => false,
    }
}

/// The provider id of a cloud cleanup request; `llm_client` keys its
/// no-redirect client on it.
pub const PROVIDER_ID: &str = "cloud_cleanup";

/// The provider to call, or why there is none.
fn provider_for(settings: &AppSettings) -> Result<PostProcessProvider, CloudFailure> {
    let (base_url, api_format) = match settings.cloud_cleanup_provider {
        CloudCleanupProvider::Anthropic => (
            ANTHROPIC_BASE_URL.to_string(),
            PostProcessApiFormat::Anthropic,
        ),
        CloudCleanupProvider::OpenaiCompatible => (
            settings.cloud_cleanup_base_url.trim().to_string(),
            PostProcessApiFormat::OpenAi,
        ),
    };
    if !endpoint_allowed(&base_url) {
        return Err(CloudFailure::NotConfigured);
    }
    Ok(PostProcessProvider {
        id: PROVIDER_ID.to_string(),
        label: "Cloud cleanup".to_string(),
        base_url,
        allow_base_url_edit: false,
        models_endpoint: None,
        supports_structured_output: false,
        api_format,
    })
}

/// Whether a dictation's cleanup should try the cloud first: the setting is on
/// and an endpoint and model are filled in. Off by default, and off sends
/// nothing anywhere.
pub fn is_active(settings: &AppSettings) -> bool {
    settings.cloud_cleanup_enabled
        && !settings.cloud_cleanup_model.trim().is_empty()
        && provider_for(settings).is_ok()
}

/// Splits the cleanup prompt into the request's system and user parts. A prompt
/// that places the transcript itself with `${output}` goes out as one user
/// message, like the local legacy mode.
fn request_parts(prompt: &str, transcription: &str) -> (Option<String>, String) {
    if prompt.contains("${output}") {
        (None, prompt.replace("${output}", transcription))
    } else {
        (Some(prompt.trim().to_string()), transcription.to_string())
    }
}

/// Sends `transcription` to the configured cloud model under `prompt` and
/// returns its raw reply. Gives up after `timeout`.
pub async fn request(
    settings: &AppSettings,
    key: &str,
    prompt: &str,
    transcription: &str,
    timeout: Duration,
) -> Result<String, CloudFailure> {
    let provider = provider_for(settings)?;
    let model = settings.cloud_cleanup_model.trim();
    if model.is_empty() {
        return Err(CloudFailure::NotConfigured);
    }
    request_to(&provider, key, model, prompt, transcription, timeout).await
}

async fn request_to(
    provider: &PostProcessProvider,
    key: &str,
    model: &str,
    prompt: &str,
    transcription: &str,
    timeout: Duration,
) -> Result<String, CloudFailure> {
    let (system, user) = request_parts(prompt, transcription);
    let call = llm_client::send_cleanup_request(provider, key.to_string(), model, system, user);
    let result = match tokio::time::timeout(timeout, call).await {
        Ok(result) => result,
        Err(_) => return Err(CloudFailure::Timeout),
    };
    match result {
        Ok(Some(text)) if !text.trim().is_empty() => Ok(text),
        Ok(_) => Err(CloudFailure::Empty),
        Err(e) => Err(classify_error(&e)),
    }
}

/// Reduces an `llm_client` error to a kind. Its text can carry what the
/// provider answered, so only the status code is read from it and the rest is
/// dropped.
fn classify_error(error: &str) -> CloudFailure {
    let status = error
        .strip_prefix("API request failed with status ")
        .and_then(|rest| rest.get(..3))
        .and_then(|digits| digits.parse::<u16>().ok());
    match status {
        Some(401) | Some(403) => CloudFailure::KeyRejected,
        Some(code) => CloudFailure::Status(code),
        None => CloudFailure::Network,
    }
}

/// What the Test button reports. The frontend turns each into text.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Type)]
#[serde(rename_all = "snake_case")]
pub enum CloudTestResult {
    Ok,
    NotConfigured,
    MissingKey,
    KeyRejected,
    Timeout,
    Network,
    Failed,
}

impl From<CloudFailure> for CloudTestResult {
    fn from(failure: CloudFailure) -> Self {
        match failure {
            CloudFailure::NotConfigured => Self::NotConfigured,
            CloudFailure::KeyRejected => Self::KeyRejected,
            CloudFailure::Timeout => Self::Timeout,
            CloudFailure::Network => Self::Network,
            CloudFailure::Status(_) | CloudFailure::Empty => Self::Failed,
        }
    }
}

/// A made-up sentence and a plain instruction: the test checks the endpoint,
/// the model name and the key, and sends none of the user's own text or prompt.
const TEST_PROMPT: &str =
    "Remove the filler words from this text and reply with only the result: ${output}";
const TEST_SENTENCE: &str = "um this is uh a test";

/// Runs one real request with the saved settings and the stored key.
pub async fn test(settings: &AppSettings, keys: &dyn KeyStore) -> CloudTestResult {
    // Test works on a copy that is on, so it can be tried before turning the
    // setting on.
    let mut settings = settings.clone();
    settings.cloud_cleanup_enabled = true;
    if !is_active(&settings) {
        return CloudTestResult::NotConfigured;
    }
    let Some(key) = stored_key(keys) else {
        return CloudTestResult::MissingKey;
    };
    match request(&settings, &key, TEST_PROMPT, TEST_SENTENCE, CLOUD_TIMEOUT).await {
        Ok(_) => CloudTestResult::Ok,
        Err(failure) => {
            log::warn!("Cloud cleanup test failed: {failure:?}");
            failure.into()
        }
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::KeyStore;
    use std::sync::Mutex;

    /// An in-memory key store that counts reads.
    #[derive(Default)]
    pub struct MemoryKeys {
        pub key: Mutex<Option<String>>,
        pub reads: Mutex<usize>,
    }

    impl MemoryKeys {
        pub fn with(key: &str) -> Self {
            Self {
                key: Mutex::new(Some(key.to_string())),
                reads: Mutex::new(0),
            }
        }
    }

    impl KeyStore for MemoryKeys {
        fn get(&self) -> Result<Option<String>, String> {
            *self.reads.lock().unwrap() += 1;
            Ok(self.key.lock().unwrap().clone())
        }
        fn set(&self, key: &str) -> Result<(), String> {
            *self.key.lock().unwrap() = Some(key.to_string());
            Ok(())
        }
        fn clear(&self) -> Result<(), String> {
            *self.key.lock().unwrap() = None;
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::MemoryKeys;
    use super::*;
    use crate::settings::get_default_settings;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc;
    use std::thread;

    /// A fake key, obviously not real.
    const FAKE_KEY: &str = "FAKE-not-a-real-key-0000";

    /// Answers the first request with `status` and `body`, hands back the raw
    /// request.
    fn serve(status: u16, body: &'static str) -> (String, mpsc::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let (sent, received) = mpsc::channel();
        thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut chunk = [0; 8192];
            loop {
                let text = String::from_utf8_lossy(&request).to_lowercase();
                let complete = text.split_once("\r\n\r\n").is_some_and(|(head, rest)| {
                    head.split("\r\n")
                        .find_map(|l| l.strip_prefix("content-length: "))
                        .and_then(|n| n.trim().parse::<usize>().ok())
                        .is_some_and(|n| rest.len() >= n)
                });
                if complete {
                    break;
                }
                match stream.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => request.extend_from_slice(&chunk[..n]),
                }
            }
            let _ = sent.send(String::from_utf8_lossy(&request).into_owned());
            let response = format!(
                "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(response.as_bytes());
        });
        (format!("http://{address}"), received)
    }

    /// Accepts a connection and never answers.
    fn serve_silent() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        thread::spawn(move || {
            let held = listener.accept();
            thread::sleep(Duration::from_secs(5));
            drop(held);
        });
        format!("http://{address}")
    }

    fn cloud_settings(base_url: &str) -> AppSettings {
        let mut settings = get_default_settings();
        settings.cloud_cleanup_enabled = true;
        settings.cloud_cleanup_provider = CloudCleanupProvider::OpenaiCompatible;
        settings.cloud_cleanup_base_url = base_url.to_string();
        settings.cloud_cleanup_model = "fake-model".to_string();
        settings
    }

    fn run(
        settings: &AppSettings,
        prompt: &str,
        text: &str,
        timeout: Duration,
    ) -> Result<String, CloudFailure> {
        tauri::async_runtime::block_on(request(settings, FAKE_KEY, prompt, text, timeout))
    }

    #[test]
    fn it_is_off_by_default_and_needs_a_model_and_an_endpoint() {
        let mut settings = get_default_settings();
        assert!(!settings.cloud_cleanup_enabled);
        assert!(!is_active(&settings));
        settings = cloud_settings("http://127.0.0.1:1");
        assert!(is_active(&settings));
        settings.cloud_cleanup_model = "  ".into();
        assert!(!is_active(&settings));
        settings = cloud_settings("");
        assert!(!is_active(&settings));
    }

    #[test]
    fn a_plain_http_endpoint_off_this_machine_is_refused() {
        assert!(!is_active(&cloud_settings("http://example.com/v1")));
        assert!(!is_active(&cloud_settings("ftp://example.com/v1")));
        assert!(is_active(&cloud_settings("https://example.com/v1")));
        assert!(is_active(&cloud_settings("http://localhost:11434/v1")));
    }

    #[test]
    fn the_openai_request_carries_the_prompt_text_and_key_as_a_bearer_token() {
        let (url, received) = serve(200, r#"{"choices":[{"message":{"content":"clean text"}}]}"#);
        let reply = run(
            &cloud_settings(&url),
            "Clean this up.",
            "um clean text",
            Duration::from_secs(5),
        );
        assert_eq!(reply, Ok("clean text".to_string()));
        let request = received.recv_timeout(Duration::from_secs(5)).unwrap();
        let lower = request.to_lowercase();
        assert!(lower.contains(&format!(
            "authorization: bearer {}",
            FAKE_KEY.to_lowercase()
        )));
        assert!(request.contains("Clean this up."), "{request}");
        assert!(request.contains("um clean text"), "{request}");
        assert!(request.contains("fake-model"), "{request}");
    }

    #[test]
    fn an_output_placeholder_puts_the_text_in_the_one_user_message() {
        let (system, user) = request_parts("Fix: ${output} thanks", "um hi");
        assert_eq!(system, None);
        assert_eq!(user, "Fix: um hi thanks");
        let (system, user) = request_parts("Fix it.", "um hi");
        assert_eq!(system.as_deref(), Some("Fix it."));
        assert_eq!(user, "um hi");
    }

    #[test]
    fn the_anthropic_request_uses_the_messages_api_with_the_key_header() {
        let (url, received) = serve(200, r#"{"content":[{"type":"text","text":"clean"}]}"#);
        let provider = PostProcessProvider {
            id: "cloud_cleanup".into(),
            label: "x".into(),
            base_url: url,
            allow_base_url_edit: false,
            models_endpoint: None,
            supports_structured_output: false,
            api_format: PostProcessApiFormat::Anthropic,
        };
        let reply = tauri::async_runtime::block_on(request_to(
            &provider,
            FAKE_KEY,
            "fake-model",
            "Clean this up.",
            "um hi",
            Duration::from_secs(5),
        ));
        assert_eq!(reply, Ok("clean".to_string()));
        let request = received.recv_timeout(Duration::from_secs(5)).unwrap();
        let lower = request.to_lowercase();
        assert!(lower.starts_with("post /messages"), "{request}");
        assert!(lower.contains(&format!("x-api-key: {}", FAKE_KEY.to_lowercase())));
        assert!(lower.contains("anthropic-version"));
        assert!(
            request.contains("\"system\":\"Clean this up.\""),
            "{request}"
        );
    }

    #[test]
    fn a_rejected_key_is_reported_without_the_providers_words() {
        let (url, _) = serve(401, r#"{"error":"bad key sk-FAKE-leak"}"#);
        assert_eq!(
            run(&cloud_settings(&url), "p", "t", Duration::from_secs(5)),
            Err(CloudFailure::KeyRejected)
        );
        let (url, _) = serve(500, "oops");
        assert_eq!(
            run(&cloud_settings(&url), "p", "t", Duration::from_secs(5)),
            Err(CloudFailure::Status(500))
        );
        assert_eq!(
            classify_error("HTTP request failed (kind: connect)"),
            CloudFailure::Network
        );
    }

    #[test]
    fn a_redirect_is_never_followed_so_the_text_and_key_stay_put() {
        let (target, received) = serve(200, r#"{"choices":[{"message":{"content":"leaked"}}]}"#);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut chunk = [0; 8192];
            let _ = stream.read(&mut chunk);
            let response = format!(
                "HTTP/1.1 307 X\r\nlocation: {target}/elsewhere\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
            );
            let _ = stream.write_all(response.as_bytes());
        });
        let result = run(
            &cloud_settings(&format!("http://{address}")),
            "p",
            "um secret words",
            Duration::from_secs(5),
        );
        assert!(result.is_err(), "{result:?}");
        assert!(
            received.recv_timeout(Duration::from_millis(700)).is_err(),
            "the redirect target was contacted"
        );
    }

    #[test]
    fn a_silent_endpoint_times_out() {
        let url = serve_silent();
        let started = std::time::Instant::now();
        assert_eq!(
            run(&cloud_settings(&url), "p", "t", Duration::from_millis(300)),
            Err(CloudFailure::Timeout)
        );
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn an_empty_reply_is_a_failure() {
        let (url, _) = serve(200, r#"{"choices":[{"message":{"content":"  "}}]}"#);
        assert_eq!(
            run(&cloud_settings(&url), "p", "t", Duration::from_secs(5)),
            Err(CloudFailure::Empty)
        );
    }

    #[test]
    fn test_reports_each_way_it_can_fail_and_sends_no_user_text() {
        // Missing key: nothing is sent.
        let none = MemoryKeys::default();
        assert_eq!(
            tauri::async_runtime::block_on(test(&cloud_settings("http://127.0.0.1:1"), &none)),
            CloudTestResult::MissingKey
        );
        // Not configured: no model.
        let keys = MemoryKeys::with(FAKE_KEY);
        let mut settings = cloud_settings("http://127.0.0.1:1");
        settings.cloud_cleanup_model.clear();
        assert_eq!(
            tauri::async_runtime::block_on(test(&settings, &keys)),
            CloudTestResult::NotConfigured
        );
        // Works while the setting is still off, and sends only the made-up sentence.
        let (url, received) = serve(
            200,
            r#"{"choices":[{"message":{"content":"this is a test"}}]}"#,
        );
        let mut settings = cloud_settings(&url);
        settings.cloud_cleanup_enabled = false;
        assert_eq!(
            tauri::async_runtime::block_on(test(&settings, &keys)),
            CloudTestResult::Ok
        );
        let request = received.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(request.contains(TEST_SENTENCE), "{request}");
        // A bad key.
        let (url, _) = serve(401, "{}");
        assert_eq!(
            tauri::async_runtime::block_on(test(&cloud_settings(&url), &keys)),
            CloudTestResult::KeyRejected
        );
    }

    #[test]
    fn a_blank_stored_key_counts_as_no_key() {
        let keys = MemoryKeys::with("   ");
        assert_eq!(stored_key(&keys), None);
        keys.set(FAKE_KEY).unwrap();
        assert_eq!(stored_key(&keys).as_deref(), Some(FAKE_KEY));
        keys.clear().unwrap();
        assert_eq!(stored_key(&keys), None);
    }
}
