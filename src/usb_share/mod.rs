#[cfg(windows)]
use hbb_common::log;
use hbb_common::message_proto::{usb_stream, Message, UsbClose, UsbStream};
#[cfg(windows)]
use link::{FromPeer, Link};
use link::ToPeer;
#[cfg(windows)]
use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, Mutex},
};
#[cfg(windows)]
use usbip::ClassRights;

#[cfg_attr(not(windows), allow(dead_code))]
pub mod link;
#[cfg(any(target_os = "linux", target_arch = "x86_64", target_arch = "x86"))]
pub mod serve;
#[cfg_attr(not(windows), allow(dead_code))]
pub mod usbip;
#[cfg(any(target_os = "linux", target_arch = "x86_64", target_arch = "x86"))]
pub mod viewer;
#[cfg(windows)]
pub mod win_ffi;
#[cfg(windows)]
pub mod win_host;
#[cfg(all(windows, target_arch = "x86"))]
pub mod helper;
#[cfg(all(windows, any(target_arch = "x86_64", target_arch = "x86")))]
pub mod win_share;
#[cfg(target_os = "linux")]
pub mod linux_share;
#[cfg(all(windows, any(target_arch = "x86_64", target_arch = "x86")))]
pub use win_share as local;
#[cfg(target_os = "linux")]
pub use linux_share as local;

#[cfg(all(windows, any(target_arch = "x86_64", target_arch = "x86")))]
pub const SERVICE_IPC: &str = "";
#[cfg(target_os = "linux")]
pub const SERVICE_IPC: &str = crate::POSTFIX_SERVICE;

#[cfg(windows)]
pub const OPTION: &str = "enable-usb-devices";
#[cfg(windows)]
pub const NOT_ALLOWED: &str = "USB devices are not allowed on the remote computer.";
pub const TOO_MANY: &str = "Up to 4 USB devices can be shared at once.";

#[cfg(windows)]
pub fn host_supported() -> bool {
    crate::platform::is_installed()
        && windows_is_x64()
        && hbb_common::platform::windows::is_windows_version_or_greater(10, 0, 18362, 0, 0)
}

#[cfg(windows)]
pub fn host_ready() -> bool {
    crate::platform::is_root() && host_supported()
}

#[cfg(windows)]
pub fn windows_is_x64() -> bool {
    let var = |key: &str| std::env::var(key).unwrap_or_default().to_ascii_uppercase();
    let native = var("PROCESSOR_ARCHITEW6432");
    if native.is_empty() {
        var("PROCESSOR_ARCHITECTURE") == "AMD64"
    } else {
        native == "AMD64"
    }
}

pub fn message(id: u32, part: usb_stream::Union) -> Message {
    let mut msg = Message::new();
    msg.set_usb_stream(UsbStream {
        id,
        union: Some(part),
        ..Default::default()
    });
    msg
}

pub fn to_message(out: ToPeer) -> Message {
    match out {
        ToPeer::Opened(id) => message(id, usb_stream::Union::Opened(true)),
        ToPeer::Data(id, bytes) => message(id, usb_stream::Union::Data(bytes.into())),
        ToPeer::Window(id, bytes) => message(id, usb_stream::Union::Window(bytes)),
        ToPeer::Closed(id, reason) => message(
            id,
            usb_stream::Union::Close(UsbClose {
                reason,
                ..Default::default()
            }),
        ),
    }
}

#[cfg(windows)]
fn from_part(part: usb_stream::Union) -> Option<FromPeer> {
    match part {
        usb_stream::Union::Data(bytes) => Some(FromPeer::Data(bytes.to_vec())),
        usb_stream::Union::Window(bytes) => Some(FromPeer::Window(bytes)),
        usb_stream::Union::Close(_) => Some(FromPeer::Close),
        _ => None,
    }
}

pub fn clean_name(name: &str) -> String {
    name.chars().filter(|c| !c.is_control()).take(64).collect()
}

#[cfg(windows)]
pub type Watch = Arc<dyn Fn(Vec<String>, Option<String>) + Send + Sync>;

#[cfg(windows)]
#[derive(Default)]
pub struct Host {
    links: HashMap<u32, (Link, Option<ClassRights>)>,
    attached: Arc<Mutex<BTreeMap<u32, String>>>,
}

#[cfg(windows)]
fn watched(id: u32, label: String, attached: Arc<Mutex<BTreeMap<u32, String>>>, watch: Watch, emit: link::Emit) -> link::Emit {
    Arc::new(move |out| {
        let change = {
            let mut now = attached.lock().unwrap();
            match &out {
                ToPeer::Opened(i) if *i == id => now.insert(id, label.clone()).is_none().then(|| Some(label.clone())),
                ToPeer::Closed(i, _) if *i == id => now.remove(&id).map(|_| None),
                _ => None,
            }
            .map(|new| (now.values().cloned().collect::<Vec<_>>(), new))
        };
        if let Some((now, new)) = change {
            watch(now, new);
        }
        emit(out);
    })
}

#[cfg(windows)]
impl Host {
    pub fn handle(&mut self, stream: UsbStream, rights: Option<ClassRights>, emit: link::Emit, watch: impl FnOnce() -> Watch) {
        self.links.retain(|_, (link, _)| !link.is_finished());
        let id = stream.id;
        match stream.union {
            Some(usb_stream::Union::Open(open)) => {
                let Some(rights) = rights else {
                    emit(ToPeer::Closed(id, NOT_ALLOWED.to_owned()));
                    return;
                };
                if self.links.contains_key(&id) {
                    emit(ToPeer::Closed(id, link::LINK_ENDED.to_owned()));
                    return;
                }
                if self.links.len() >= link::MAX_DEVICES {
                    emit(ToPeer::Closed(id, TOO_MANY.to_owned()));
                    return;
                }
                let name = clean_name(&open.name);
                log::info!(
                    "USB sharing: the technician shared {} ({:04x}:{:04x}) as stream {}",
                    name,
                    open.vendor,
                    open.product,
                    id
                );
                let label = format!("{} ({:04x}:{:04x})", name, open.vendor, open.product);
                let emit = watched(id, label, self.attached.clone(), watch(), emit);
                self.links.insert(id, (link::start_host(id, rights, emit), Some(rights)));
            }
            Some(part) => {
                if let (Some(message), Some((link, _))) = (from_part(part), self.links.get(&id)) {
                    link.send(message);
                }
            }
            None => {}
        }
    }

    pub fn recheck(&mut self, rights: Option<ClassRights>) {
        self.links.retain(|_, (link, _)| !link.is_finished());
        for (id, (link, then)) in self.links.iter_mut() {
            if *then != rights {
                log::info!("USB sharing: permissions changed for stream {}", id);
                *then = rights;
                link.send(FromPeer::Rights(rights));
            }
        }
    }

    pub fn is_active(&self) -> bool {
        !self.links.is_empty()
    }
}
