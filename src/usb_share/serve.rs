use super::{link, local, viewer};
use crate::ipc::Data;
use hbb_common::{log, tokio};
use std::sync::Mutex;

static HELD: Mutex<Vec<String>> = Mutex::new(Vec::new());

pub fn give_back_left_over() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    if !crate::platform::is_root() {
        return;
    }
    ONCE.call_once(|| {
        std::thread::spawn(local::give_back_all);
    });
}

pub fn give_back_taken(taken: Vec<String>) {
    if taken.is_empty() {
        return;
    }
    std::thread::spawn(move || {
        for instance in taken {
            log::info!("USB sharing: the technician app went away, giving back {}", instance);
            local::give_back(&instance);
            HELD.lock().unwrap().retain(|held| !held.eq_ignore_ascii_case(&instance));
        }
    });
}

pub async fn answer(data: &Data, trusted: bool, peer_uid: Option<u32>, postfix: &str, taken: &mut Vec<String>) -> Option<Data> {
    let (instance, take) = match data {
        Data::UsbTake(instance) => (instance.clone(), true),
        Data::UsbGiveBack(instance) => (instance.clone(), false),
        _ => return None,
    };
    if !trusted || postfix != super::SERVICE_IPC || !crate::platform::is_root() {
        return Some(Data::UsbDone(viewer::SERVICE_NEEDED.to_owned()));
    }
    if take {
        {
            let mut held = HELD.lock().unwrap();
            if held.iter().any(|h| h.eq_ignore_ascii_case(&instance)) {
                return Some(Data::UsbDone(viewer::ALREADY_SHARED.to_owned()));
            }
            if held.len() >= link::MAX_DEVICES {
                return Some(Data::UsbDone(super::TOO_MANY.to_owned()));
            }
            held.push(instance.clone());
        }
        let result = tokio::task::spawn_blocking({
            let instance = instance.clone();
            move || take_for_peer(&instance, peer_uid)
        })
        .await
        .unwrap_or_else(|_| Err(local::SWITCH_FAILED.to_owned()));
        match result {
            Ok(()) => {
                taken.push(instance);
                Some(Data::UsbDone(String::new()))
            }
            Err(error) => {
                HELD.lock().unwrap().retain(|h| !h.eq_ignore_ascii_case(&instance));
                Some(Data::UsbDone(error))
            }
        }
    } else {
        if !taken.iter().any(|t| t.eq_ignore_ascii_case(&instance)) {
            return Some(Data::UsbDone(String::new()));
        }
        taken.retain(|t| !t.eq_ignore_ascii_case(&instance));
        let _ = tokio::task::spawn_blocking({
            let instance = instance.clone();
            move || local::give_back(&instance)
        })
        .await;
        HELD.lock().unwrap().retain(|h| !h.eq_ignore_ascii_case(&instance));
        Some(Data::UsbDone(String::new()))
    }
}

#[cfg(windows)]
fn take_for_peer(instance: &str, _peer_uid: Option<u32>) -> Result<(), String> {
    local::take_device(instance)
}

#[cfg(target_os = "linux")]
fn take_for_peer(instance: &str, peer_uid: Option<u32>) -> Result<(), String> {
    local::take_device(instance, peer_uid)
}
