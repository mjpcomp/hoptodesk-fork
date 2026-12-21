use hbb_common::{
    config::{Config, PeerConfig},
    log,
    tokio::sync::Mutex as AsyncMutex,
};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

pub const ARG: &str = "--session-network";
pub const EU: &str = "eu";
pub const STANDARD: &str = "standard";
pub const OUTSIDE_EU_AGREED: &str = "outside-eu-agreed";
pub const LINK_MARKER: &str = "sessionnetworkeu";

const EU_SIGNAL_HOST: &str = "signal-euonly.hoptodesk.com";
const EU_CACHE_FILE: &str = "api-cache-eu.json";
const OUTSIDE_FLAG: &str = "outside_connections_after_warning";
const PEER_NETWORK_OPTION: &str = "session-network";

const OWN_NETWORK: u8 = 0;
const EU_NETWORK: u8 = 1;
const STANDARD_NETWORK: u8 = 2;

static MODE: AtomicU8 = AtomicU8::new(OWN_NETWORK);
static OUTSIDE_AGREED: AtomicBool = AtomicBool::new(false);
static OUTSIDE_DECLINED: AtomicBool = AtomicBool::new(false);
static OUTSIDE_RECORDED: AtomicBool = AtomicBool::new(false);
static EU_LOOKUP_TRIED: AtomicBool = AtomicBool::new(false);
static STANDARD_DOCUMENT: AsyncMutex<Option<serde_json::Value>> = AsyncMutex::const_new(None);
static EU_DOCUMENT: AsyncMutex<Option<serde_json::Value>> = AsyncMutex::const_new(None);

fn app_has_own_network() -> bool {
    !hbb_common::api::local_network_host().is_empty()
        || !Config::get_option("custom-rendezvous-server").is_empty()
        || !Config::get_option("custom-api-url").is_empty()
}

pub fn device_on_eu_network() -> bool {
    hbb_common::api::local_api_json()
        .map_or(false, |api_json| api_json["rendezvousssl"]["host"].as_str() == Some(EU_SIGNAL_HOST))
}

pub fn outside_allowed() -> bool {
    hbb_common::api::local_api_json().map_or(false, |api_json| {
        api_json["rendezvousssl"]["host"].as_str() == Some(EU_SIGNAL_HOST)
            && api_json[OUTSIDE_FLAG].as_bool() == Some(true)
    }) && Config::get_option("custom-rendezvous-server").is_empty()
}

pub fn apply(name: &str) {
    match name {
        EU => {
            if app_has_own_network() {
                log::info!("Session network eu ignored: this app has its own network");
                return;
            }
            MODE.store(EU_NETWORK, Ordering::SeqCst);
            log::info!("This session uses the EU only network");
        }
        STANDARD => {
            if !go_outside() {
                log::info!("Session network standard ignored: the account does not allow connections outside the EU only network");
            }
        }
        OUTSIDE_EU_AGREED => {
            if outside_allowed() {
                OUTSIDE_AGREED.store(true, Ordering::SeqCst);
                log::info!("Connections outside the EU only network agreed for this session");
            } else {
                log::info!("Outside EU agreement ignored: the account does not allow connections outside the EU only network");
            }
        }
        _ => log::info!("Unknown session network {:?} ignored", name),
    }
}

pub fn apply_remembered(peer_id: &str) {
    if MODE.load(Ordering::SeqCst) != OWN_NETWORK {
        return;
    }
    let remembered = PeerConfig::load(peer_id).options.get(PEER_NETWORK_OPTION).cloned();
    if remembered.as_deref() == Some(EU) {
        apply(EU);
    }
}

pub fn start_session(peer_id: &str) {
    EU_LOOKUP_TRIED.store(false, Ordering::SeqCst);
    OUTSIDE_AGREED.store(false, Ordering::SeqCst);
    OUTSIDE_DECLINED.store(false, Ordering::SeqCst);
    OUTSIDE_RECORDED.store(false, Ordering::SeqCst);
    if MODE
        .compare_exchange(STANDARD_NETWORK, OWN_NETWORK, Ordering::SeqCst, Ordering::SeqCst)
        .is_ok()
    {
        crate::turn_client::forget_servers();
    }
    apply_remembered(peer_id);
}

pub fn remember(options: &mut HashMap<String, String>) {
    match MODE.load(Ordering::SeqCst) {
        EU_NETWORK => {
            options.insert(PEER_NETWORK_OPTION.to_owned(), EU.to_owned());
        }
        OWN_NETWORK => {
            options.remove(PEER_NETWORK_OPTION);
        }
        _ => {}
    }
}

fn mode() -> u8 {
    let mode = MODE.load(Ordering::SeqCst);
    if mode == STANDARD_NETWORK && !outside_allowed() {
        MODE.store(OWN_NETWORK, Ordering::SeqCst);
        crate::turn_client::forget_servers();
        log::info!("Connections outside the EU only network were turned off, this session is back on the EU only network");
        return OWN_NETWORK;
    }
    mode
}

pub fn leave() {
    if MODE
        .compare_exchange(EU_NETWORK, OWN_NETWORK, Ordering::SeqCst, Ordering::SeqCst)
        .is_ok()
    {
        log::info!("Peer found on this app's own network, not on the EU only network");
    }
}

pub fn look_on_eu() -> bool {
    if MODE.load(Ordering::SeqCst) != OWN_NETWORK
        || app_has_own_network()
        || EU_LOOKUP_TRIED.swap(true, Ordering::SeqCst)
    {
        return false;
    }
    MODE.store(EU_NETWORK, Ordering::SeqCst);
    log::info!("Peer not found on the standard network, looking on the EU only network");
    true
}

pub fn back_to_own() {
    if MODE
        .compare_exchange(EU_NETWORK, OWN_NETWORK, Ordering::SeqCst, Ordering::SeqCst)
        .is_ok()
    {
        log::info!("Peer not found on the EU only network either");
    }
}

pub fn is_eu() -> bool {
    MODE.load(Ordering::SeqCst) == EU_NETWORK
}

pub fn is_outside() -> bool {
    mode() == STANDARD_NETWORK
}

pub fn may_ask_outside() -> bool {
    MODE.load(Ordering::SeqCst) == OWN_NETWORK
        && !OUTSIDE_DECLINED.load(Ordering::SeqCst)
        && outside_allowed()
}

pub fn outside_agreed() -> bool {
    OUTSIDE_AGREED.load(Ordering::SeqCst) && may_ask_outside()
}

pub fn go_outside() -> bool {
    if !outside_allowed() {
        return false;
    }
    MODE.store(STANDARD_NETWORK, Ordering::SeqCst);
    log::info!(
        "{}",
        hbb_common::brand::text("This session leaves the EU only network and uses the standard HopToDesk Network")
    );
    true
}

pub fn decline_outside() {
    OUTSIDE_DECLINED.store(true, Ordering::SeqCst);
    log::info!("Connection outside the EU only network declined");
}

pub fn record_outside(peer_id: &str, session_type: &str) {
    if is_outside() && !OUTSIDE_RECORDED.swap(true, Ordering::SeqCst) {
        crate::dashboard::queue_outside_eu_session(peer_id, session_type);
    }
}

pub fn child_args() -> Vec<String> {
    match mode() {
        EU_NETWORK => vec![ARG.to_owned(), EU.to_owned()],
        STANDARD_NETWORK => vec![ARG.to_owned(), STANDARD.to_owned()],
        _ => Vec::new(),
    }
}

async fn standard_document() -> Option<serde_json::Value> {
    let mut cached = STANDARD_DOCUMENT.lock().await;
    if cached.is_none() {
        match hbb_common::api::call_public_api().await {
            Ok(document) if document.is_object() => *cached = Some(document),
            Ok(_) => log::warn!("Standard network settings are not an object"),
            Err(err) => log::warn!("Cannot load the standard network settings: {}", err.0),
        }
    }
    cached.clone()
}

async fn eu_document() -> Option<serde_json::Value> {
    let mut cached = EU_DOCUMENT.lock().await;
    if cached.is_none() {
        *cached = match hbb_common::api::call_public_network_api(EU).await {
            Ok(document) if names_eu_signal(&document) => {
                save_eu_copy(&document);
                Some(document)
            }
            Ok(_) => {
                log::warn!("The EU only network settings do not name the EU only signal server");
                saved_eu_copy()
            }
            Err(err) => {
                log::warn!("Cannot load the EU only network settings: {}", err.0);
                saved_eu_copy()
            }
        };
    }
    cached.clone()
}

fn names_eu_signal(document: &serde_json::Value) -> bool {
    document["rendezvousssl"]["host"].as_str() == Some(EU_SIGNAL_HOST)
}

fn save_eu_copy(document: &serde_json::Value) {
    if let Err(err) = std::fs::write(Config::path(EU_CACHE_FILE), document.to_string()) {
        log::warn!("Cannot save the EU only network settings: {}", err);
    }
}

fn saved_eu_copy() -> Option<serde_json::Value> {
    let saved = std::fs::read_to_string(Config::path(EU_CACHE_FILE)).ok()?;
    let document = serde_json::from_str(&saved).ok().filter(names_eu_signal)?;
    log::info!("Using the saved EU only network settings");
    Some(document)
}

pub async fn signal_server() -> Option<String> {
    match mode() {
        EU_NETWORK => Some(
            eu_document()
                .await
                .map(|document| Config::signal_list(&document))
                .unwrap_or_default(),
        ),
        STANDARD_NETWORK => Some(
            standard_document()
                .await
                .map(|document| Config::signal_list(&document))
                .unwrap_or_default(),
        ),
        _ => None,
    }
}

pub async fn api_json() -> Option<serde_json::Value> {
    match mode() {
        EU_NETWORK => Some(eu_document().await.unwrap_or_else(|| serde_json::json!({}))),
        STANDARD_NETWORK => Some(standard_document().await.unwrap_or_else(|| serde_json::json!({}))),
        _ => None,
    }
}
