use hbb_common::{
    base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine},
    bail,
    config::Config,
    log,
    password_security::{decrypt_str_or_original, encrypt_str_or_original},
    rand::{self, RngCore},
    serde_derive::{Deserialize, Serialize},
    serde_json::{self, json, Value},
    tokio, ResultType,
};
#[cfg(not(feature = "flutter"))]
use hbb_common::tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::mpsc,
};
use sha2::{Digest, Sha256};
#[cfg(not(feature = "flutter"))]
use std::sync::{atomic::AtomicUsize, Arc};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        atomic::{AtomicU64, Ordering},
        Mutex,
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const US_DASHBOARD: &str = "https://dashboard.hoptodesk.com";
const EU_DASHBOARD: &str = "https://eu.dashboard.hoptodesk.com";
const STORE_FILE: &str = "DashboardSignIn.json";
const SEAL_VERSION: &str = "00";
const SEAL_MAX_LEN: usize = 512;
const SCOPE: &str = "connect";
const PENDING_TTL_SECS: u64 = 900;
#[cfg(not(feature = "flutter"))]
const REGISTERED_REDIRECT: &str = "http://127.0.0.1/oauth/callback";
#[cfg(not(feature = "flutter"))]
const CALLBACK_PATH: &str = "/oauth/callback";
#[cfg(not(feature = "flutter"))]
const REQUEST_MAX_BYTES: usize = 8192;
#[cfg(not(feature = "flutter"))]
const REQUEST_READ_SECS: u64 = 5;
#[cfg(not(feature = "flutter"))]
const MAX_OPEN_REQUESTS: usize = 8;
const REQUEST_TIMEOUT_SECS: u64 = 30;
#[cfg(feature = "flutter")]
const PHONE_LINK_PREFIX: &str = "hoptodesk://";
const CLIENT_KEEP_SECS: u64 = 20 * 86400;
const ACCESS_SLACK_SECS: u64 = 60;
const MAX_DEVICES: u32 = 5000;
const NAME_MAX_CHARS: usize = 64;
const SIGNED_OUT: &str = "Signed out";
const SIGN_IN_FAILED: &str = "dashboard_sign_in_failed_tip";
const UNREACHABLE: &str = "dashboard_unreachable_tip";
const CONNECT_FAILED: &str = "dashboard_connect_failed_tip";
pub const OPTION_ENABLE: &str = "enable-dashboard-devices";
const WOL_SENT: &str = "wol_sent_tip";
const WOL_ALREADY_ONLINE: &str = "wol_already_online_tip";
const WOL_NO_RELAY: &str = "wol_no_relay_tip";
const WOL_OWN_NETWORK: &str = "wol_own_network_tip";
const WOL_NO_MAC: &str = "wol_no_mac_tip";
const WOL_SIGN_IN: &str = "wol_sign_in_tip";
const WOL_FAILED: &str = "wol_failed_tip";

#[derive(Serialize, Deserialize, Default, Clone)]
#[serde(default)]
struct Store {
    base: String,
    client_id: String,
    access_token: String,
    access_expires_at: u64,
    refresh_token: String,
    clients: HashMap<String, RegisteredClient>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pending: Option<SavedSignIn>,
}

#[derive(Serialize, Deserialize, Default, Clone)]
#[serde(default)]
struct SavedSignIn {
    state: String,
    verifier: String,
    bases: Vec<String>,
    client_ids: Vec<String>,
    redirect: String,
    started_at: u64,
}

#[derive(Serialize, Deserialize, Default, Clone)]
#[serde(default)]
struct RegisteredClient {
    id: String,
    redirect: String,
    at: u64,
}

#[derive(Clone)]
#[cfg_attr(feature = "flutter", allow(dead_code))]
struct PendingSignIn {
    state: String,
    verifier: String,
    bases: Vec<String>,
    client_ids: Vec<String>,
    redirect: String,
    port: u16,
    started_at: u64,
    generation: u64,
}

struct Session {
    busy: bool,
    error: String,
    email: String,
    network_type: String,
    devices: Vec<Value>,
    loaded_at: u64,
}

static SESSION: Mutex<Session> = Mutex::new(Session {
    busy: false,
    error: String::new(),
    email: String::new(),
    network_type: String::new(),
    devices: Vec::new(),
    loaded_at: 0,
});

static STORE_LOCK: Mutex<()> = Mutex::new(());
static PENDING: Mutex<Option<PendingSignIn>> = Mutex::new(None);
static SIGN_IN_GENERATION: AtomicU64 = AtomicU64::new(0);
static CONNECTING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
#[cfg(not(feature = "flutter"))]
static WAKE_RESULT: Mutex<String> = Mutex::new(String::new());
#[cfg(feature = "flutter")]
static EU_PEERS: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn store_path() -> PathBuf {
    Config::path(STORE_FILE)
}

fn load_store() -> Store {
    std::fs::read_to_string(store_path())
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn save_store(store: &Store) {
    let path = store_path();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).ok();
    }
    let Ok(text) = serde_json::to_string(store) else {
        return;
    };
    let temp = path.with_extension("json.tmp");
    if std::fs::write(&temp, text).is_err() {
        return;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(0o600)).ok();
    }
    if std::fs::rename(&temp, &path).is_err() {
        std::fs::remove_file(&temp).ok();
    }
}

fn update_store(change: impl FnOnce(&mut Store)) -> Store {
    let _guard = STORE_LOCK.lock().unwrap();
    let mut store = load_store();
    change(&mut store);
    save_store(&store);
    store
}

fn seal(secret: &str) -> String {
    if secret.is_empty() {
        String::new()
    } else {
        encrypt_str_or_original(secret, SEAL_VERSION, SEAL_MAX_LEN)
    }
}

fn unseal(sealed: &str) -> String {
    decrypt_str_or_original(sealed, SEAL_VERSION).0
}

fn random_token(len: usize) -> String {
    let mut bytes = vec![0u8; len];
    rand::thread_rng().fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

fn pkce_challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

fn encode_component(value: &str) -> String {
    value
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{:02X}", b),
        })
        .collect()
}

fn query_value(query: &str, name: &str) -> Option<String> {
    query.split('&').find_map(|pair| {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        (key == name).then(|| crate::dashboard::percent_decode_path(&value.replace('+', " ")))
    })
}

#[cfg(not(feature = "flutter"))]
fn callback_query(request: &str, port: u16) -> Option<String> {
    let mut lines = request.split("\r\n");
    let mut request_line = lines.next()?.split(' ');
    let (method, target, version) = (request_line.next()?, request_line.next()?, request_line.next()?);
    if method != "GET" || !version.starts_with("HTTP/1.") || request_line.next().is_some() {
        return None;
    }
    let query = target.strip_prefix(CALLBACK_PATH)?.strip_prefix('?')?;
    let expected_host = format!("127.0.0.1:{port}");
    let hosts: Vec<&str> = lines
        .take_while(|line| !line.is_empty())
        .filter_map(|line| line.split_once(':'))
        .filter(|(name, _)| name.trim().eq_ignore_ascii_case("host"))
        .map(|(_, value)| value.trim())
        .collect();
    (hosts == [expected_host.as_str()]).then(|| query.to_owned())
}

#[cfg(not(feature = "flutter"))]
fn http_reply(status: &str, location: Option<&str>) -> String {
    let location = location.map(|url| format!("Location: {url}\r\n")).unwrap_or_default();
    format!(
        "HTTP/1.1 {status}\r\n{location}Content-Length: 0\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\n\r\n"
    )
}

fn sign_in_bases() -> Vec<String> {
    let linked = crate::dashboard::dashboard_origin();
    if linked == EU_DASHBOARD {
        vec![EU_DASHBOARD.to_owned(), US_DASHBOARD.to_owned()]
    } else if linked == US_DASHBOARD || linked.is_empty() {
        vec![US_DASHBOARD.to_owned(), EU_DASHBOARD.to_owned()]
    } else {
        vec![linked]
    }
}

fn is_custom_build() -> bool {
    !hbb_common::config::custom_build_id().is_empty()
}

pub fn is_available() -> bool {
    !is_custom_build() || Config::get_option(OPTION_ENABLE) == "Y"
}

pub fn tab_shown() -> bool {
    tab_shown_for(
        is_custom_build(),
        Config::get_option(OPTION_ENABLE) == "Y",
        !crate::ui_interface::get_option("dashboard_user_id").is_empty(),
        signed_in(),
    )
}

fn tab_shown_for(custom_build: bool, enabled_in_build: bool, linked: bool, signed_in: bool) -> bool {
    if custom_build {
        enabled_in_build
    } else {
        linked || signed_in
    }
}

#[cfg(not(feature = "flutter"))]
fn sign_in_or_own_network_tip() -> &'static str {
    if tab_shown() {
        WOL_SIGN_IN
    } else {
        WOL_OWN_NETWORK
    }
}

fn client_label() -> String {
    let kind = if cfg!(feature = "flutter") { "mobile" } else { "desktop" };
    format!("{} {} app", crate::common::get_app_name(), kind)
}

fn oauth_error(data: &Value, fallback: &str) -> String {
    data["error_description"]
        .as_str()
        .or_else(|| data["error"].as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback)
        .to_owned()
}

async fn post_form(url: &str, fields: &[(&str, &str)]) -> ResultType<(u16, Value)> {
    let resp = crate::common::make_http_client()
        .post(url)
        .timeout(Duration::from_secs(REQUEST_TIMEOUT_SECS))
        .form(fields)
        .send()
        .await?;
    let status = resp.status().as_u16();
    Ok((status, resp.json().await.unwrap_or_default()))
}

async fn registered_client_id(base: &str, redirect: &str) -> ResultType<String> {
    let redirect = redirect.to_owned();
    let saved = load_store().clients.get(base).cloned();
    if let Some(client) = saved {
        if client.redirect == redirect
            && !client.id.is_empty()
            && now().saturating_sub(client.at) < CLIENT_KEEP_SECS
        {
            return Ok(client.id);
        }
    }
    let resp = crate::common::make_http_client()
        .post(format!("{base}/oauth/register"))
        .timeout(Duration::from_secs(REQUEST_TIMEOUT_SECS))
        .json(&json!({
            "client_name": client_label(),
            "redirect_uris": [redirect],
            "grant_types": ["authorization_code", "refresh_token"],
            "token_endpoint_auth_method": "none",
        }))
        .send()
        .await?;
    let ok = resp.status().is_success();
    let data: Value = resp.json().await.unwrap_or_default();
    let id = data["client_id"].as_str().unwrap_or_default().to_owned();
    if !ok || id.is_empty() {
        bail!("{}", oauth_error(&data, "Could not reach the dashboard"));
    }
    let base = base.to_owned();
    let saved_id = id.clone();
    update_store(move |store| {
        store.clients.insert(
            base,
            RegisteredClient {
                id: saved_id,
                redirect,
                at: now(),
            },
        );
    });
    Ok(id)
}

async fn prepare_sign_in(
    registered: &str,
    redirect: String,
    port: u16,
    generation: u64,
) -> ResultType<(String, PendingSignIn)> {
    let bases = sign_in_bases();
    let mut client_ids = Vec::new();
    for (index, base) in bases.iter().enumerate() {
        match registered_client_id(base, registered).await {
            Ok(id) => client_ids.push(id),
            Err(err) if index > 0 => {
                log::warn!("Dashboard sign-in: second region not available: {}", err);
                client_ids.push(String::new());
            }
            Err(err) => return Err(err),
        }
    }
    let verifier = random_token(48);
    let state = random_token(16);
    let mut params = vec![
        ("client_id", client_ids[0].clone()),
        ("redirect_uri", redirect.clone()),
        ("response_type", "code".to_owned()),
        ("code_challenge", pkce_challenge(&verifier)),
        ("code_challenge_method", "S256".to_owned()),
        ("scope", SCOPE.to_owned()),
        ("state", state.clone()),
    ];
    if let Some(peer) = client_ids.get(1).filter(|id| !id.is_empty()) {
        params.push(("peer_client_id", peer.clone()));
    }
    let query = params
        .iter()
        .map(|(k, v)| format!("{}={}", k, encode_component(v)))
        .collect::<Vec<_>>()
        .join("&");
    let url = format!("{}/oauth/authorize?{}", bases[0], query);
    let pending = PendingSignIn {
        state,
        verifier,
        bases,
        client_ids,
        redirect,
        port,
        started_at: now(),
        generation,
    };
    Ok((url, pending))
}

fn run_in_background<F, Fut>(work: F)
where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: std::future::Future<Output = ()>,
{
    std::thread::spawn(move || {
        match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(runtime) => runtime.block_on(work()),
            Err(err) => log::error!("Dashboard devices: no runtime: {}", err),
        }
    });
}

fn set_busy(busy: bool) {
    let mut session = SESSION.lock().unwrap();
    session.busy = busy;
    if busy {
        session.error.clear();
    }
}

fn set_error(kind: &str, detail: &dyn std::fmt::Display) {
    log::warn!("Dashboard devices: {}: {}", kind, detail);
    let mut session = SESSION.lock().unwrap();
    session.busy = false;
    session.error = kind.to_owned();
}

#[cfg(not(feature = "flutter"))]
pub fn start_sign_in() {
    set_busy(true);
    let generation = SIGN_IN_GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
    run_in_background(move || async move {
        let listener = match TcpListener::bind(("127.0.0.1", 0)).await {
            Ok(listener) => listener,
            Err(err) => return set_error(SIGN_IN_FAILED, &err),
        };
        let port = match listener.local_addr() {
            Ok(address) => address.port(),
            Err(err) => return set_error(SIGN_IN_FAILED, &err),
        };
        let redirect = format!("http://127.0.0.1:{port}{CALLBACK_PATH}");
        let (url, pending) = match prepare_sign_in(REGISTERED_REDIRECT, redirect, port, generation).await {
            Ok(prepared) => prepared,
            Err(err) => return set_error(UNREACHABLE, &err),
        };
        {
            let mut current = PENDING.lock().unwrap();
            if SIGN_IN_GENERATION.load(Ordering::SeqCst) != generation {
                drop(current);
                set_busy(false);
                return;
            }
            *current = Some(pending.clone());
        }
        crate::ui::open_in_browser(&url);
        set_busy(false);
        wait_for_callback(listener, pending).await;
    });
}

pub fn cancel_sign_in() {
    SIGN_IN_GENERATION.fetch_add(1, Ordering::SeqCst);
    *PENDING.lock().unwrap() = None;
    #[cfg(feature = "flutter")]
    update_store(|store| store.pending = None);
}

#[cfg(not(feature = "flutter"))]
fn is_current(generation: u64) -> bool {
    PENDING
        .lock()
        .unwrap()
        .as_ref()
        .map_or(false, |pending| pending.generation == generation)
}

#[cfg(not(feature = "flutter"))]
fn take_pending(generation: u64) -> bool {
    let mut current = PENDING.lock().unwrap();
    if current.as_ref().map_or(false, |pending| pending.generation == generation) {
        *current = None;
        true
    } else {
        false
    }
}

#[cfg(not(feature = "flutter"))]
async fn wait_for_callback(listener: TcpListener, pending: PendingSignIn) {
    let pending = Arc::new(pending);
    let open_requests = Arc::new(AtomicUsize::new(0));
    let (answered, mut answers) = mpsc::channel::<String>(1);
    loop {
        if !is_current(pending.generation) {
            return;
        }
        if now().saturating_sub(pending.started_at) >= PENDING_TTL_SECS {
            take_pending(pending.generation);
            return;
        }
        tokio::select! {
            Some(query) = answers.recv() => {
                if take_pending(pending.generation) {
                    set_busy(true);
                    finish_sign_in(&pending, &query).await;
                }
                return;
            }
            accepted = listener.accept() => {
                let Ok((stream, _)) = accepted else {
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    continue;
                };
                if open_requests.load(Ordering::SeqCst) >= MAX_OPEN_REQUESTS {
                    continue;
                }
                open_requests.fetch_add(1, Ordering::SeqCst);
                let (pending, answered, open_requests) = (pending.clone(), answered.clone(), open_requests.clone());
                tokio::spawn(async move {
                    answer_request(stream, &pending, answered).await;
                    open_requests.fetch_sub(1, Ordering::SeqCst);
                });
            }
            _ = tokio::time::sleep(Duration::from_secs(1)) => {}
        }
    }
}

#[cfg(not(feature = "flutter"))]
async fn read_request(stream: &mut TcpStream) -> Option<String> {
    let mut request = Vec::new();
    let mut chunk = [0u8; 1024];
    let read = async {
        while request.len() < REQUEST_MAX_BYTES {
            let count = stream.read(&mut chunk).await.ok()?;
            if count == 0 {
                break;
            }
            request.extend_from_slice(&chunk[..count]);
            if request.windows(4).any(|window| window == b"\r\n\r\n") {
                break;
            }
        }
        Some(())
    };
    tokio::time::timeout(Duration::from_secs(REQUEST_READ_SECS), read).await.ok()??;
    Some(String::from_utf8_lossy(&request).into_owned())
}

#[cfg(not(feature = "flutter"))]
async fn answer_request(mut stream: TcpStream, pending: &PendingSignIn, answered: mpsc::Sender<String>) {
    let query = read_request(&mut stream)
        .await
        .and_then(|request| callback_query(&request, pending.port));
    let reply = match query {
        None => http_reply("404 Not Found", None),
        Some(query) if query_value(&query, "state").as_deref() == Some(pending.state.as_str()) => {
            let _ = answered.try_send(query);
            let done = format!("{}/oauth/authorize?done=app", pending.bases[0]);
            http_reply("302 Found", Some(&done))
        }
        Some(_) => http_reply("400 Bad Request", None),
    };
    let _ = stream.write_all(reply.as_bytes()).await;
    let _ = stream.shutdown().await;
}

async fn redeem_code(pending: &PendingSignIn, code: &str) -> Result<Store, String> {
    let redirect = pending.redirect.clone();
    let mut last_error = String::from("Sign-in failed");
    for (index, base) in pending.bases.iter().enumerate() {
        let Some(client_id) = pending.client_ids.get(index).filter(|id| !id.is_empty()) else {
            continue;
        };
        let fields = [
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", redirect.as_str()),
            ("client_id", client_id.as_str()),
            ("code_verifier", pending.verifier.as_str()),
        ];
        match post_form(&format!("{base}/oauth/token"), &fields).await {
            Ok((200, data)) => {
                let access = data["access_token"].as_str().unwrap_or_default();
                let refresh = data["refresh_token"].as_str().unwrap_or_default();
                if access.is_empty() || refresh.is_empty() {
                    return Err("The dashboard sent no sign-in".to_owned());
                }
                return Ok(Store {
                    base: base.clone(),
                    client_id: client_id.clone(),
                    access_token: seal(access),
                    access_expires_at: now() + data["expires_in"].as_u64().unwrap_or(3600),
                    refresh_token: seal(refresh),
                    ..Default::default()
                });
            }
            Ok((_, data)) => {
                last_error = oauth_error(&data, "Sign-in failed");
                let other_region = matches!(data["error"].as_str(), Some("invalid_grant" | "invalid_client"));
                if !other_region {
                    break;
                }
            }
            Err(err) => {
                last_error = err.to_string();
                break;
            }
        }
    }
    Err(last_error)
}

async fn finish_sign_in(pending: &PendingSignIn, query: &str) {
    let result = match (query_value(query, "code"), query_value(query, "error")) {
        (Some(code), _) if !code.is_empty() => redeem_code(pending, &code).await,
        (_, Some(err)) if err == "access_denied" => Err(String::new()),
        (_, error) => Err(query_value(query, "error_description")
            .or(error)
            .unwrap_or_else(|| "Sign-in failed".to_owned())),
    };
    match result {
        Ok(signed_in) => {
            update_store(|store| {
                store.base = signed_in.base;
                store.client_id = signed_in.client_id;
                store.access_token = signed_in.access_token;
                store.access_expires_at = signed_in.access_expires_at;
                store.refresh_token = signed_in.refresh_token;
            });
            log::info!("Dashboard sign-in finished");
            set_busy(false);
        }
        Err(message) if message.is_empty() => set_busy(false),
        Err(message) => set_error(SIGN_IN_FAILED, &message),
    }
}

async fn access_token() -> ResultType<(String, String)> {
    let store = {
        let _guard = STORE_LOCK.lock().unwrap();
        load_store()
    };
    let refresh = unseal(&store.refresh_token);
    if store.base.is_empty() || refresh.is_empty() {
        bail!(SIGNED_OUT);
    }
    let access = unseal(&store.access_token);
    if !access.is_empty() && store.access_expires_at > now() + ACCESS_SLACK_SECS {
        return Ok((store.base, access));
    }
    let fields = [
        ("grant_type", "refresh_token"),
        ("refresh_token", refresh.as_str()),
        ("client_id", store.client_id.as_str()),
    ];
    let (status, data) = post_form(&format!("{}/oauth/token", store.base), &fields).await?;
    let new_access = data["access_token"].as_str().unwrap_or_default().to_owned();
    let new_refresh = data["refresh_token"].as_str().unwrap_or_default().to_owned();
    if status == 200 && !new_access.is_empty() && !new_refresh.is_empty() {
        let expires = now() + data["expires_in"].as_u64().unwrap_or(3600);
        let sealed_access = seal(&new_access);
        let sealed_refresh = seal(&new_refresh);
        update_store(|s| {
            s.access_token = sealed_access;
            s.refresh_token = sealed_refresh;
            s.access_expires_at = expires;
        });
        return Ok((store.base, new_access));
    }
    if status == 401 || data["error"].as_str() == Some("invalid_grant") {
        let used = store.refresh_token.clone();
        let latest = update_store(|s| {
            if s.refresh_token == used {
                s.access_token.clear();
                s.refresh_token.clear();
                s.access_expires_at = 0;
            }
        });
        if latest.refresh_token != used && latest.access_expires_at > now() + ACCESS_SLACK_SECS {
            return Ok((latest.base.clone(), unseal(&latest.access_token)));
        }
        bail!(SIGNED_OUT);
    }
    bail!("{}", oauth_error(&data, "Could not reach the dashboard"));
}

async fn api(action: &str, body: Value) -> ResultType<Value> {
    let (base, token) = access_token().await?;
    let resp = crate::common::make_http_client()
        .post(format!("{}/api?action={}", base, encode_component(action)))
        .timeout(Duration::from_secs(REQUEST_TIMEOUT_SECS))
        .bearer_auth(token)
        .json(&body)
        .send()
        .await?;
    let status = resp.status().as_u16();
    let data: Value = resp.json().await.unwrap_or_default();
    if status == 401 {
        forget_tokens();
        bail!(SIGNED_OUT);
    }
    if !(200..300).contains(&status) || data["success"].as_bool() == Some(false) {
        bail!("{}", data["error"].as_str().unwrap_or("Request failed"));
    }
    Ok(data)
}

fn forget_tokens() {
    update_store(|s| {
        s.access_token.clear();
        s.refresh_token.clear();
        s.access_expires_at = 0;
    });
}

fn wake_tip(status: u16, data: &Value) -> &'static str {
    if data["note"].as_str() == Some("already_online") {
        return WOL_ALREADY_ONLINE;
    }
    if (200..300).contains(&status) && data["ok"].as_bool() == Some(true) {
        return WOL_SENT;
    }
    match data["reason"].as_str().or_else(|| data["code"].as_str()) {
        Some("no_lan_relay") => WOL_NO_RELAY,
        Some("not_found") => WOL_OWN_NETWORK,
        Some("no_mac") | Some("no_ip") => WOL_NO_MAC,
        _ => WOL_FAILED,
    }
}

async fn wake_request(id: &str) -> ResultType<&'static str> {
    let (base, token) = access_token().await?;
    let resp = crate::common::make_http_client()
        .post(format!("{}/api?action=wakeDevice", base))
        .timeout(Duration::from_secs(REQUEST_TIMEOUT_SECS))
        .bearer_auth(token)
        .json(&json!({ "device_id": id }))
        .send()
        .await?;
    let status = resp.status().as_u16();
    let data: Value = resp.json().await.unwrap_or_default();
    if status == 401 {
        forget_tokens();
        bail!(SIGNED_OUT);
    }
    Ok(wake_tip(status, &data))
}

fn signed_in() -> bool {
    let _guard = STORE_LOCK.lock().unwrap();
    let store = load_store();
    !store.refresh_token.is_empty() && !store.base.is_empty()
}

#[cfg(not(feature = "flutter"))]
fn set_wake_result(tip: &str) {
    *WAKE_RESULT.lock().unwrap() = tip.to_owned();
}

#[cfg(not(feature = "flutter"))]
pub fn wake(id: String, sent_on_lan: bool) {
    WAKE_RESULT.lock().unwrap().clear();
    if !is_available() || !signed_in() {
        let tip = if sent_on_lan {
            WOL_SENT
        } else {
            sign_in_or_own_network_tip()
        };
        return set_wake_result(tip);
    }
    run_in_background(move || async move {
        let tip = match wake_request(&id).await {
            Ok(WOL_ALREADY_ONLINE) => WOL_ALREADY_ONLINE,
            Ok(_) if sent_on_lan => WOL_SENT,
            Ok(tip) => tip,
            Err(err) => {
                log::warn!("Dashboard devices: wake request failed: {}", err);
                let signed_out = err.to_string() == SIGNED_OUT;
                if signed_out {
                    clear_session();
                }
                if sent_on_lan {
                    WOL_SENT
                } else if signed_out {
                    sign_in_or_own_network_tip()
                } else {
                    WOL_FAILED
                }
            }
        };
        set_wake_result(tip);
    });
}

#[cfg(not(feature = "flutter"))]
pub fn wake_result() -> String {
    WAKE_RESULT.lock().unwrap().clone()
}

fn slim_device(device: &Value) -> Option<Value> {
    let id = match &device["device_id"] {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => return None,
    };
    let os = device["os"].as_str().unwrap_or_default();
    if id.is_empty() || os.to_lowercase().starts_with("chrome") {
        return None;
    }
    Some(json!({
        "id": id,
        "name": device["name"].as_str().unwrap_or_default(),
        "computer_name": device["computer_name"].as_str().unwrap_or_default(),
        "group": device["group_name"].as_str().unwrap_or_default(),
        "os": os,
        "online": device["status"].as_str() == Some("online"),
    }))
}

pub fn refresh() {
    set_busy(true);
    run_in_background(|| async {
        let result = async {
            let context = api("getConnectContext", json!({})).await?;
            let list = api(
                "getDevices",
                json!({ "per_page": MAX_DEVICES, "sort_by": "name" }),
            )
            .await?;
            Ok::<_, hbb_common::anyhow::Error>((context, list))
        }
        .await;
        match result {
            Ok((context, list)) => {
                let devices = list["devices"]
                    .as_array()
                    .map(|all| all.iter().filter_map(slim_device).collect())
                    .unwrap_or_default();
                let mut session = SESSION.lock().unwrap();
                session.email = context["email"].as_str().unwrap_or_default().to_owned();
                session.network_type = context["network_type"].as_str().unwrap_or_default().to_owned();
                session.devices = devices;
                session.loaded_at = now();
                session.busy = false;
                session.error.clear();
            }
            Err(err) => {
                let message = err.to_string();
                if message == SIGNED_OUT {
                    clear_session();
                } else {
                    set_error(UNREACHABLE, &message);
                }
            }
        }
    });
}

fn clear_session() {
    let mut session = SESSION.lock().unwrap();
    session.busy = false;
    session.error.clear();
    session.email.clear();
    session.network_type.clear();
    session.devices.clear();
    session.loaded_at = 0;
}

fn on_eu_network(network_type: &str, device: &Value) -> bool {
    if network_type != "eu" {
        return false;
    }
    let os = device["os"].as_str().unwrap_or_default().to_lowercase();
    if ["windows", "mac", "darwin", "linux"].iter().any(|p| os.starts_with(p)) {
        return true;
    }
    let version: Vec<u32> = device["client_version"]
        .as_str()
        .unwrap_or_default()
        .split('.')
        .map(|part| part.parse().unwrap_or(0))
        .collect();
    let (major, minor, patch) = (
        *version.first().unwrap_or(&0),
        *version.get(1).unwrap_or(&0),
        *version.get(2).unwrap_or(&0),
    );
    os.starts_with("android") && (major, minor, patch) >= (1, 46, 70)
}

fn is_set(value: &Value) -> bool {
    value.as_bool().unwrap_or_else(|| value.as_i64().map_or(false, |n| n != 0))
}

struct Credentials {
    password: String,
    easy_access_token: String,
    sso_code: String,
    saved_on_this_device: bool,
}

async fn credentials(device: &Value) -> ResultType<Credentials> {
    let id = device["device_id"].as_str().unwrap_or_default().to_owned();
    let mut out = Credentials {
        password: String::new(),
        easy_access_token: String::new(),
        sso_code: String::new(),
        saved_on_this_device: crate::ui_interface::peer_has_password(id.clone()),
    };
    if is_set(&device["has_saved_password"]) {
        out.password = api("getDevicePassword", json!({ "device_id": id, "purpose": "connect" }))
            .await?["password"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
    }
    if is_set(&device["easy_access"]) {
        match api("mintEasyAccessToken", json!({ "device_id": id })).await {
            Ok(data) => {
                out.easy_access_token = data["token"].as_str().unwrap_or_default().to_owned()
            }
            Err(err) if err.to_string() == SIGNED_OUT => return Err(err),
            Err(err) => log::warn!("Dashboard devices: no Easy Access pass: {}", err),
        }
    }
    if is_set(&device["sso_enabled"])
        && out.password.is_empty()
        && out.easy_access_token.is_empty()
    {
        if let Ok(data) = api("getMySsoCode", json!({})).await {
            out.sso_code = data["sso_code"].as_str().unwrap_or_default().to_owned();
        }
    }
    Ok(out)
}

async fn device_details(id: &str) -> ResultType<Value> {
    let data = api("getDevices", json!({ "search": id, "per_page": 50 })).await?;
    data["devices"]
        .as_array()
        .and_then(|all| {
            all.iter().find(|d| match &d["device_id"] {
                Value::String(s) => s == id,
                Value::Number(n) => n.to_string() == id,
                _ => false,
            })
        })
        .cloned()
        .map(|mut d| {
            d["device_id"] = json!(id);
            d
        })
        .ok_or_else(|| hbb_common::anyhow::anyhow!("Device not found"))
}

fn name_peer(id: &str, name: &str) {
    let alias = name.trim();
    let has_own_alias =
        !crate::ui_interface::get_peer_option(id.to_owned(), "alias".to_owned()).is_empty();
    if !alias.is_empty() && !has_own_alias {
        let alias: String = alias.chars().take(NAME_MAX_CHARS).collect();
        crate::ui_interface::set_peer_option(id.to_owned(), "alias".to_owned(), alias);
    }
}

fn secret_pair(credentials: Credentials) -> (String, String) {
    let pass = if !credentials.password.is_empty() {
        credentials.password
    } else if credentials.saved_on_this_device {
        String::new()
    } else if !credentials.easy_access_token.is_empty() {
        credentials.easy_access_token.clone()
    } else {
        credentials.sso_code.clone()
    };
    let token = if !credentials.easy_access_token.is_empty() {
        credentials.easy_access_token
    } else {
        credentials.sso_code
    };
    (pass, token)
}

async fn log_connect(id: &str, label: &str) {
    log_connect_as(id, label, "app_dashboard_connect", "Connection started from the Dashboard Devices tab in the app").await;
}

async fn log_connect_as(id: &str, label: &str, action: &str, started_from: &str) {
    api(
        "logActivity",
        json!({
            "action_type": "connect",
            "action": action,
            "description": format!("{}: {}", started_from, label),
            "target_type": "device",
            "target_id": id,
            "target_name": label,
        }),
    )
    .await
    .ok();
}

#[cfg(not(feature = "flutter"))]
pub struct CommandLineSecrets {
    pub password: String,
    pub token: String,
    pub eu_network: bool,
}

#[cfg(not(feature = "flutter"))]
const COMMAND_LINE_LOOKUP_SECS: u64 = 6;

#[cfg(not(feature = "flutter"))]
fn plain_device_id(id: &str) -> bool {
    (6..=20).contains(&id.len()) && id.chars().all(|c| c.is_ascii_alphanumeric())
}

#[cfg(not(feature = "flutter"))]
fn block_on_with_limit<F: std::future::Future>(
    work: F,
    limit: Duration,
) -> Option<Result<F::Output, tokio::time::error::Elapsed>> {
    block_on(async move { tokio::time::timeout(limit, work).await })
}

#[cfg(not(feature = "flutter"))]
pub fn command_line_secrets(id: &str) -> Option<CommandLineSecrets> {
    if !plain_device_id(id) || !is_available() || !signed_in() {
        return None;
    }
    let lookup = async {
        let (context, device) =
            tokio::try_join!(api("getConnectContext", json!({})), device_details(id))?;
        let credentials = credentials(&device).await?;
        Ok::<_, hbb_common::anyhow::Error>((context, device, credentials))
    };
    let found = block_on_with_limit(lookup, Duration::from_secs(COMMAND_LINE_LOOKUP_SECS))?;
    let (context, device, credentials) = match found {
        Ok(Ok(found)) => found,
        Ok(Err(err)) => {
            log::info!("Command line connect: no account sign-in for {}: {}", id, err);
            return None;
        }
        Err(_) => {
            log::warn!("Command line connect: the dashboard did not answer for {}", id);
            return None;
        }
    };
    let name = device["name"].as_str().unwrap_or_default().to_owned();
    let eu_network = on_eu_network(context["network_type"].as_str().unwrap_or_default(), &device);
    let (password, token) = secret_pair(credentials);
    if password.is_empty() && token.is_empty() {
        return None;
    }
    name_peer(id, &name);
    let label = if name.is_empty() { id.to_owned() } else { name };
    block_on(log_connect_as(
        id,
        &label,
        "app_command_line_connect",
        "Connection started from the command line in the app",
    ));
    log::info!("Command line connect: using the account sign-in for {}", id);
    Some(CommandLineSecrets { password, token, eu_network })
}

#[cfg(not(feature = "flutter"))]
fn start_session(id: &str, name: &str, network: Option<&str>, credentials: Credentials) {
    name_peer(id, name);
    let (pass, token) = secret_pair(credentials);
    crate::ui::connect_with_secrets(id.to_owned(), pass, token, network);
}

#[cfg(not(feature = "flutter"))]
pub fn connect(id: String) {
    if CONNECTING.swap(true, Ordering::SeqCst) {
        return;
    }
    set_busy(true);
    run_in_background(move || async move {
        let network_type = SESSION.lock().unwrap().network_type.clone();
        let result = async {
            let device = device_details(&id).await?;
            let credentials = credentials(&device).await?;
            Ok::<_, hbb_common::anyhow::Error>((device, credentials))
        }
        .await;
        match result {
            Ok((device, credentials)) => {
                let name = device["name"].as_str().unwrap_or_default().to_owned();
                let label = if name.is_empty() { id.clone() } else { name.clone() };
                let network = on_eu_network(&network_type, &device)
                    .then_some(crate::session_network::EU);
                start_session(&id, &name, network, credentials);
                set_busy(false);
                log_connect(&id, &label).await;
            }
            Err(err) => {
                let message = err.to_string();
                if message == SIGNED_OUT {
                    clear_session();
                } else {
                    set_error(CONNECT_FAILED, &message);
                }
            }
        }
        CONNECTING.store(false, Ordering::SeqCst);
    });
}

pub fn sign_out() {
    let store = update_store(|_| {});
    let _ = std::fs::remove_file(store_path());
    clear_session();
    let token = if store.refresh_token.is_empty() {
        unseal(&store.access_token)
    } else {
        unseal(&store.refresh_token)
    };
    if store.base.is_empty() || token.is_empty() {
        return;
    }
    run_in_background(move || async move {
        let fields = [("token", token.as_str()), ("client_id", store.client_id.as_str())];
        if let Err(err) = post_form(&format!("{}/oauth/revoke", store.base), &fields).await {
            log::warn!("Dashboard sign-out: could not revoke: {}", err);
        }
    });
}

pub fn state() -> String {
    let store = {
        let _guard = STORE_LOCK.lock().unwrap();
        load_store()
    };
    let signed_in = !store.refresh_token.is_empty() && !store.base.is_empty();
    let pending = PENDING
        .lock()
        .unwrap()
        .as_ref()
        .map_or(false, |p| now().saturating_sub(p.started_at) < PENDING_TTL_SECS);
    let pending = pending || store.pending.as_ref().map_or(false, |p| still_waiting(p.started_at, now()));
    let session = SESSION.lock().unwrap();
    let error = session.error.clone();
    let sign_up = if !is_custom_build() && !cfg!(feature = "flutter") {
        format!("{}/sign-up", sign_in_bases()[0])
    } else {
        String::new()
    };
    json!({
        "signed_in": signed_in,
        "pending": pending && !signed_in,
        "busy": session.busy,
        "error": error,
        "email": if signed_in { session.email.clone() } else { String::new() },
        "loaded": signed_in && session.loaded_at > 0,
        "devices": if signed_in { session.devices.clone() } else { Vec::new() },
        "sign_up_url": sign_up,
    })
    .to_string()
}

pub fn clear_error() {
    SESSION.lock().unwrap().error.clear();
}

fn still_waiting(started_at: u64, now: u64) -> bool {
    now.saturating_sub(started_at) < PENDING_TTL_SECS
}

#[cfg_attr(not(feature = "flutter"), allow(dead_code))]
fn state_matches(expected: &str, started_at: u64, given: &str, now: u64) -> bool {
    !given.is_empty() && expected == given && still_waiting(started_at, now)
}

#[cfg_attr(not(feature = "flutter"), allow(dead_code))]
fn app_callback(uri_prefix: &str) -> String {
    format!("{uri_prefix}oauth/callback")
}

#[cfg_attr(not(feature = "flutter"), allow(dead_code))]
fn same_peer(planned: &str, peer_id: &str) -> bool {
    !planned.is_empty()
        && (peer_id == planned || peer_id.strip_prefix(planned).map_or(false, |rest| rest.starts_with('/')))
}

fn block_on<F: std::future::Future>(work: F) -> Option<F::Output> {
    match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => Some(runtime.block_on(work)),
        Err(err) => {
            log::error!("Dashboard devices: no runtime: {}", err);
            None
        }
    }
}

#[cfg(feature = "flutter")]
pub fn start_app_sign_in() -> String {
    let generation = SIGN_IN_GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
    clear_error();
    let redirect = app_callback(PHONE_LINK_PREFIX);
    let (url, pending) = match block_on(prepare_sign_in(&redirect, redirect.clone(), 0, generation)) {
        Some(Ok(prepared)) => prepared,
        Some(Err(err)) => {
            set_error(UNREACHABLE, &err);
            return String::new();
        }
        None => return String::new(),
    };
    {
        let mut current = PENDING.lock().unwrap();
        if SIGN_IN_GENERATION.load(Ordering::SeqCst) != generation {
            return String::new();
        }
        *current = Some(pending.clone());
    }
    let saved = SavedSignIn {
        state: pending.state.clone(),
        verifier: seal(&pending.verifier),
        bases: pending.bases.clone(),
        client_ids: pending.client_ids.clone(),
        redirect: pending.redirect.clone(),
        started_at: pending.started_at,
    };
    update_store(move |store| store.pending = Some(saved));
    url
}

#[cfg(feature = "flutter")]
fn saved_pending_for(state: &str) -> Option<PendingSignIn> {
    let store = {
        let _guard = STORE_LOCK.lock().unwrap();
        load_store()
    };
    let saved = store.pending?;
    if !state_matches(&saved.state, saved.started_at, state, now()) {
        return None;
    }
    let verifier = unseal(&saved.verifier);
    if verifier.is_empty() {
        return None;
    }
    Some(PendingSignIn {
        state: saved.state,
        verifier,
        bases: saved.bases,
        client_ids: saved.client_ids,
        redirect: saved.redirect,
        port: 0,
        started_at: saved.started_at,
        generation: 0,
    })
}

#[cfg(feature = "flutter")]
pub fn finish_app_sign_in(query: String) -> bool {
    let state = query_value(&query, "state").unwrap_or_default();
    let in_memory = {
        let mut current = PENDING.lock().unwrap();
        let matches = current
            .as_ref()
            .map_or(false, |p| state_matches(&p.state, p.started_at, &state, now()));
        if matches {
            current.take()
        } else {
            None
        }
    };
    let Some(pending) = in_memory.or_else(|| saved_pending_for(&state)) else {
        log::warn!("Dashboard sign-in: a sign-in answer with no matching sign-in was ignored");
        return false;
    };
    SIGN_IN_GENERATION.fetch_add(1, Ordering::SeqCst);
    *PENDING.lock().unwrap() = None;
    update_store(|store| store.pending = None);
    set_busy(true);
    run_in_background(move || async move {
        finish_sign_in(&pending, &query).await;
    });
    true
}

#[cfg(feature = "flutter")]
pub fn app_connect(id: String) -> String {
    if CONNECTING.swap(true, Ordering::SeqCst) {
        return json!({ "busy": true }).to_string();
    }
    set_busy(true);
    let network_type = SESSION.lock().unwrap().network_type.clone();
    let result = block_on(async {
        let device = device_details(&id).await?;
        let credentials = credentials(&device).await?;
        Ok::<_, hbb_common::anyhow::Error>((device, credentials))
    });
    let reply = match result {
        Some(Ok((device, credentials))) => {
            let name = device["name"].as_str().unwrap_or_default().to_owned();
            let label = if name.is_empty() { id.clone() } else { name.clone() };
            name_peer(&id, &name);
            let (password, token) = secret_pair(credentials);
            let on_eu = on_eu_network(&network_type, &device);
            let mut eu_peers = EU_PEERS.lock().unwrap();
            eu_peers.retain(|peer| peer != &id);
            if on_eu {
                eu_peers.push(id.clone());
            }
            drop(eu_peers);
            set_busy(false);
            let logged_id = id.clone();
            run_in_background(move || async move {
                log_connect(&logged_id, &label).await;
            });
            json!({ "id": id, "password": password, "token": token })
        }
        Some(Err(err)) if err.to_string() == SIGNED_OUT => {
            clear_session();
            json!({ "signed_out": true })
        }
        Some(Err(err)) => {
            set_error(CONNECT_FAILED, &err);
            json!({ "error": CONNECT_FAILED })
        }
        None => {
            set_error(CONNECT_FAILED, &"no runtime");
            json!({ "error": CONNECT_FAILED })
        }
    };
    CONNECTING.store(false, Ordering::SeqCst);
    reply.to_string()
}

#[cfg(feature = "flutter")]
pub fn apply_session_network(peer_id: &str) {
    let on_eu = EU_PEERS.lock().unwrap().iter().any(|id| same_peer(id, peer_id));
    if on_eu {
        crate::session_network::apply(crate::session_network::EU);
    } else {
        crate::session_network::leave();
    }
}

#[cfg(feature = "flutter")]
pub fn app_wake(id: String) -> String {
    match block_on(wake_request(&id)) {
        Some(Ok(tip)) => tip.to_owned(),
        Some(Err(err)) if err.to_string() == SIGNED_OUT => {
            clear_session();
            WOL_SIGN_IN.to_owned()
        }
        Some(Err(err)) => {
            log::warn!("Dashboard devices: wake request failed: {}", err);
            WOL_FAILED.to_owned()
        }
        None => WOL_FAILED.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(feature = "flutter"))]
    #[test]
    fn the_lookup_limit_runs_outside_any_runtime() {
        assert_eq!(block_on_with_limit(async { 7 }, Duration::from_secs(1)).map(|r| r.ok()), Some(Some(7)));
        let slow = block_on_with_limit(async { tokio::time::sleep(Duration::from_secs(5)).await }, Duration::from_millis(20));
        assert!(matches!(slow, Some(Err(_))));
    }

    #[cfg(not(feature = "flutter"))]
    #[test]
    fn command_line_lookup_takes_plain_device_ids_only() {
        for id in ["100000001", "100000002", "abc123"] {
            assert!(plain_device_id(id), "{id}");
        }
        for id in ["", "12345", "192.168.1.5", "100000001@example", "100 000 001", "hoptodesk://connect/100000001", "1234567890123456789012"] {
            assert!(!plain_device_id(id), "{id}");
        }
    }

    #[cfg(not(feature = "flutter"))]
    #[test]
    fn only_the_browser_callback_on_this_port_is_read() {
        let ok = "GET /oauth/callback?code=a&state=b HTTP/1.1\r\nHost: 127.0.0.1:53917\r\nAccept: */*\r\n\r\n";
        assert_eq!(callback_query(ok, 53917).as_deref(), Some("code=a&state=b"));
        assert_eq!(callback_query(ok, 53918), None);
        let cases = [
            "POST /oauth/callback?code=a HTTP/1.1\r\nHost: 127.0.0.1:53917\r\n\r\n",
            "GET /oauth/callback HTTP/1.1\r\nHost: 127.0.0.1:53917\r\n\r\n",
            "GET /oauth/callbackx?code=a HTTP/1.1\r\nHost: 127.0.0.1:53917\r\n\r\n",
            "GET /favicon.ico HTTP/1.1\r\nHost: 127.0.0.1:53917\r\n\r\n",
            "GET /oauth/callback?code=a HTTP/1.1\r\nHost: localhost:53917\r\n\r\n",
            "GET /oauth/callback?code=a HTTP/1.1\r\nHost: evil.example:53917\r\n\r\n",
            "GET /oauth/callback?code=a HTTP/1.1\r\nAccept: */*\r\n\r\n",
            "GET /oauth/callback?code=a HTTP/1.1\r\nHost: 127.0.0.1:53917\r\nHost: evil.example\r\n\r\n",
            "GET /oauth/callback?code=a HTTP/1.1 extra\r\nHost: 127.0.0.1:53917\r\n\r\n",
            "GET /oauth/callback?code=a\r\nHost: 127.0.0.1:53917\r\n\r\n",
        ];
        for request in cases {
            assert_eq!(callback_query(request, 53917), None, "{request}");
        }
    }

    #[cfg(not(feature = "flutter"))]
    #[test]
    fn replies_close_and_are_not_cached() {
        let reply = http_reply("302 Found", Some("https://dashboard.example/oauth/authorize?done=app"));
        assert!(reply.starts_with("HTTP/1.1 302 Found\r\nLocation: https://dashboard.example/oauth/authorize?done=app\r\n"));
        assert!(reply.contains("Cache-Control: no-store\r\n"));
        assert!(reply.ends_with("Connection: close\r\n\r\n"));
        assert!(!http_reply("404 Not Found", None).contains("Location"));
    }

    #[test]
    fn query_values_are_decoded() {
        let query = "code=abc_-1&state=s%2B1&error_description=Access+was+denied";
        assert_eq!(query_value(query, "code").as_deref(), Some("abc_-1"));
        assert_eq!(query_value(query, "state").as_deref(), Some("s+1"));
        assert_eq!(query_value(query, "error_description").as_deref(), Some("Access was denied"));
        assert_eq!(query_value(query, "missing"), None);
    }

    #[test]
    fn pkce_challenge_is_sha256_in_base64url() {
        assert_eq!(
            pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFrULmF"),
            "pVn2dGfclEuK4psNd5aUuvrdIH8qSLYcZpYDGHC3A20"
        );
    }

    #[test]
    fn components_are_encoded() {
        assert_eq!(encode_component("a b&c=d/é"), "a%20b%26c%3Dd%2F%C3%A9");
        assert_eq!(encode_component("Az09-_.~"), "Az09-_.~");
    }

    #[test]
    fn dashboard_flags_read_as_numbers_or_booleans() {
        assert!(is_set(&json!(1)));
        assert!(is_set(&json!(true)));
        assert!(!is_set(&json!(0)));
        assert!(!is_set(&json!(false)));
        assert!(!is_set(&Value::Null));
        assert!(!is_set(&json!("1")));
        let device = json!({ "easy_access": 1, "has_saved_password": 0, "sso_enabled": 0 });
        assert!(is_set(&device["easy_access"]));
        assert!(!is_set(&device["has_saved_password"]));
        assert!(!is_set(&device["missing"]));
    }

    #[test]
    fn wake_answers_map_to_messages() {
        assert_eq!(wake_tip(200, &json!({ "success": true, "ok": true, "relays_used": 1 })), WOL_SENT);
        assert_eq!(wake_tip(200, &json!({ "success": true, "ok": true, "note": "already_online" })), WOL_ALREADY_ONLINE);
        assert_eq!(wake_tip(200, &json!({ "success": true, "ok": false, "reason": "no_lan_relay" })), WOL_NO_RELAY);
        assert_eq!(wake_tip(404, &json!({ "success": false, "code": "not_found" })), WOL_OWN_NETWORK);
        assert_eq!(wake_tip(400, &json!({ "success": false, "code": "no_mac" })), WOL_NO_MAC);
        assert_eq!(wake_tip(400, &json!({ "success": false, "code": "no_ip" })), WOL_NO_MAC);
        assert_eq!(wake_tip(403, &json!({ "success": false, "error": "This action is not available to this app" })), WOL_FAILED);
        assert_eq!(wake_tip(500, &Value::Null), WOL_FAILED);
        assert_eq!(wake_tip(200, &json!({ "success": true })), WOL_FAILED);
    }

    #[test]
    fn an_app_answer_needs_the_waiting_state() {
        let start = 1_000_000;
        assert!(state_matches("s1", start, "s1", start + 10));
        assert!(!state_matches("s1", start, "s2", start + 10));
        assert!(!state_matches("s1", start, "", start + 10));
        assert!(!state_matches("", start, "", start + 10));
        assert!(!state_matches("s1", start, "s1", start + PENDING_TTL_SECS));
    }

    #[test]
    fn the_app_callback_is_the_one_the_dashboard_accepts() {
        assert_eq!(app_callback("hoptodesk://"), "hoptodesk://oauth/callback");
        assert_eq!(app_callback("mybrand://"), "mybrand://oauth/callback");
    }

    #[test]
    fn only_the_planned_peer_uses_the_eu_network() {
        assert!(same_peer("100000001", "100000001"));
        assert!(same_peer("100000001", "100000001/r"));
        assert!(!same_peer("100000001", "1000000012"));
        assert!(!same_peer("100000001", "100000002"));
        assert!(!same_peer("", ""));
    }

    #[test]
    fn a_saved_sign_in_is_not_written_when_empty() {
        let text = serde_json::to_string(&Store::default()).unwrap();
        assert!(!text.contains("pending"));
        let old: Store = serde_json::from_str(r#"{"base":"x","refresh_token":"y"}"#).unwrap();
        assert!(old.pending.is_none());
    }

    #[test]
    fn a_password_saved_on_this_device_beats_the_easy_access_pass() {
        let pass = |password: &str, token: &str, sso: &str, saved: bool| {
            secret_pair(Credentials {
                password: password.to_owned(),
                easy_access_token: token.to_owned(),
                sso_code: sso.to_owned(),
                saved_on_this_device: saved,
            })
        };
        let token = "0123456789abcdef0123456789abcdef";
        assert_eq!(pass("", token, "", true), (String::new(), token.to_owned()));
        assert_eq!(pass("", token, "", false), (token.to_owned(), token.to_owned()));
        assert_eq!(pass("account", token, "", true), ("account".to_owned(), token.to_owned()));
        assert_eq!(pass("", "", "sso", true), (String::new(), "sso".to_owned()));
        assert_eq!(pass("", "", "sso", false), ("sso".to_owned(), "sso".to_owned()));
    }

    #[test]
    fn eu_network_follows_the_extension_rule() {
        let windows = json!({ "os": "Windows 11", "client_version": "1.46.10" });
        let old_android = json!({ "os": "Android 14", "client_version": "1.46.69" });
        let new_android = json!({ "os": "android", "client_version": "1.46.70" });
        assert!(on_eu_network("eu", &windows));
        assert!(!on_eu_network("hoptodesk", &windows));
        assert!(!on_eu_network("eu", &old_android));
        assert!(on_eu_network("eu", &new_android));
    }

    #[test]
    fn a_branded_app_shows_the_tab_when_its_build_turns_it_on() {
        assert!(tab_shown_for(true, true, false, false));
        assert!(!tab_shown_for(true, false, true, true));
        assert!(!tab_shown_for(false, false, false, false));
        assert!(tab_shown_for(false, false, true, false));
        assert!(tab_shown_for(false, false, false, true));
    }
}
