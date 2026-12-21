use super::link::{self, Emit, FromPeer, ToPeer};
use super::usbip::{self, Backend, DeviceRecord};
use super::local::{self, Device};
use crate::ipc::{self, Data};
use hbb_common::{
    log,
    message_proto::{usb_stream, Message, UsbOpen, UsbStream},
    tokio::{self, sync::mpsc},
};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const SERVICE_NEEDED: &str = "Install HopToDesk on this computer to share USB devices.";
pub const ALREADY_SHARED: &str = "This USB device is already shared.";

pub type ToPeerFn = Arc<dyn Fn(Message) + Send + Sync>;
pub type TellUser = Arc<dyn Fn(String) + Send + Sync>;

struct Entry {
    id: u32,
    session: String,
    instance: String,
    shared: bool,
    reason: String,
    to_task: mpsc::UnboundedSender<FromPeer>,
}

static ENTRIES: Mutex<Vec<Entry>> = Mutex::new(Vec::new());
static NEXT_ID: AtomicU32 = AtomicU32::new(1);

pub struct Listed {
    pub device: local::LocalDevice,
    pub id: u32,
    pub shared: bool,
    pub here: bool,
}

pub fn list(session: &str) -> Vec<Listed> {
    let entries = ENTRIES.lock().unwrap();
    local::list_devices()
        .into_iter()
        .map(|device| {
            let entry = entries.iter().find(|e| e.instance.eq_ignore_ascii_case(&device.instance_id));
            Listed {
                id: entry.map_or(0, |e| e.id),
                shared: entry.map_or(false, |e| e.shared),
                here: entry.map_or(false, |e| e.session == session),
                device,
            }
        })
        .collect()
}

pub fn share(session: &str, instance: &str, to_peer: ToPeerFn, tell_user: TellUser) -> Result<(), &'static str> {
    let (to_task, from_peer) = mpsc::unbounded_channel::<FromPeer>();
    let id = {
        let mut entries = ENTRIES.lock().unwrap();
        if entries.iter().any(|e| e.instance.eq_ignore_ascii_case(instance)) {
            return Err(ALREADY_SHARED);
        }
        if entries.iter().filter(|e| e.session == session).count() >= link::MAX_DEVICES {
            return Err(super::TOO_MANY);
        }
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        entries.push(Entry {
            id,
            session: session.to_owned(),
            instance: instance.to_owned(),
            shared: false,
            reason: String::new(),
            to_task,
        });
        id
    };
    let instance = instance.to_owned();
    tokio::spawn(async move {
        let reason = run(id, &instance, to_peer, from_peer).await;
        let stored = remove(id);
        let reason = if stored.is_empty() { reason } else { stored };
        if !reason.is_empty() {
            tell_user(reason);
        }
    });
    Ok(())
}

pub fn stop(session: &str, id: u32) {
    let entries = ENTRIES.lock().unwrap();
    if let Some(entry) = entries.iter().find(|e| e.id == id && e.session == session) {
        let _ = entry.to_task.send(FromPeer::Close);
    }
}

pub fn stop_all(session: &str) {
    let entries = ENTRIES.lock().unwrap();
    for entry in entries.iter().filter(|e| e.session == session) {
        let _ = entry.to_task.send(FromPeer::Close);
    }
}

pub fn from_peer(session: &str, stream: UsbStream) {
    let mut entries = ENTRIES.lock().unwrap();
    let Some(entry) = entries.iter_mut().find(|e| e.id == stream.id && e.session == session) else {
        return;
    };
    match stream.union {
        Some(usb_stream::Union::Opened(_)) => entry.shared = true,
        Some(usb_stream::Union::Close(close)) => {
            entry.reason = super::clean_name(&close.reason);
            let _ = entry.to_task.send(FromPeer::Close);
        }
        Some(usb_stream::Union::Data(bytes)) => {
            let _ = entry.to_task.send(FromPeer::Data(bytes.to_vec()));
        }
        Some(usb_stream::Union::Window(bytes)) => {
            let _ = entry.to_task.send(FromPeer::Window(bytes));
        }
        _ => {}
    }
}

fn remove(id: u32) -> String {
    let mut entries = ENTRIES.lock().unwrap();
    let reason = entries.iter().find(|e| e.id == id).map(|e| e.reason.clone()).unwrap_or_default();
    entries.retain(|e| e.id != id);
    reason
}

type Service = ipc::ConnectionTmpl<parity_tokio_ipc::ConnectionClient>;

async fn ask_service(service: &mut Service, data: Data) -> Result<(), String> {
    service.send(&data).await.map_err(|_| SERVICE_NEEDED.to_owned())?;
    match service.next_timeout(30_000).await {
        Ok(Some(Data::UsbDone(error))) if error.is_empty() => Ok(()),
        Ok(Some(Data::UsbDone(error))) => Err(error),
        _ => Err(SERVICE_NEEDED.to_owned()),
    }
}

fn open(instance: String) -> Result<(Arc<Device>, DeviceRecord), String> {
    let device = Arc::new(Device::open(&instance)?);
    let (descriptor, config) =
        usbip::read_descriptors(device.as_ref()).map_err(|_| local::OPEN_FAILED.to_owned())?;
    let record = DeviceRecord::from_descriptors(&descriptor, &config, device.speed())
        .ok_or_else(|| local::OPEN_FAILED.to_owned())?;
    Ok((device, record))
}

async fn run(id: u32, instance: &str, to_peer: ToPeerFn, from_peer: mpsc::UnboundedReceiver<FromPeer>) -> String {
    let mut service = match ipc::connect(1000, super::SERVICE_IPC).await {
        Ok(service) => service,
        Err(_) => return SERVICE_NEEDED.to_owned(),
    };
    if let Err(error) = ask_service(&mut service, Data::UsbTake(instance.to_owned())).await {
        return error;
    }
    let opened = tokio::task::spawn_blocking({
        let instance = instance.to_owned();
        move || {
            let name = local::list_devices()
                .into_iter()
                .find(|d| d.instance_id.eq_ignore_ascii_case(&instance))
                .map(|d| d.name)
                .unwrap_or_default();
            open(instance).map(|(device, record)| (device, record, name))
        }
    })
    .await
    .unwrap_or_else(|_| Err(local::OPEN_FAILED.to_owned()));
    let reason = match opened {
        Err(error) => error,
        Ok((device, record, name)) => {
            to_peer(super::message(
                id,
                usb_stream::Union::Open(UsbOpen {
                    name: super::clean_name(&name),
                    vendor: record.vendor as u32,
                    product: record.product as u32,
                    ..Default::default()
                }),
            ));
            log::info!("USB sharing: sharing {} as stream {}", instance, id);
            let emit: Emit = {
                let to_peer = to_peer.clone();
                Arc::new(move |out| to_peer(super::to_message(out)))
            };
            let backend: Arc<dyn Backend> = device.clone();
            let reason = link::run_share(id, backend, record, &emit, from_peer).await;
            emit(ToPeer::Closed(id, String::new()));
            for _ in 0..50 {
                if Arc::strong_count(&device) == 1 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            drop(device);
            reason
        }
    };
    if let Err(error) = ask_service(&mut service, Data::UsbGiveBack(instance.to_owned())).await {
        log::warn!("USB sharing: give back of {} failed: {}", instance, error);
    }
    log::info!("USB sharing: stopped sharing {}", instance);
    reason
}
