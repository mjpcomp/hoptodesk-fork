#![cfg_attr(target_os = "macos", allow(dead_code))]

use serde_json::{json, Map, Value};
use std::sync::{Once, OnceLock};

const MAX_MEMORY_MODULES: usize = 32;
const MAX_DRIVES: usize = 16;
const MAX_GPUS: usize = 8;
const MAX_TEXT: usize = 120;

static HARDWARE: OnceLock<Value> = OnceLock::new();
static STARTED: Once = Once::new();

pub fn snapshot(may_start: bool) -> Option<Value> {
    if may_start {
        STARTED.call_once(|| {
            std::thread::spawn(|| {
                let _ = HARDWARE.set(collect());
            });
        });
    }
    HARDWARE.get().filter(|v| v.as_object().map_or(false, |o| !o.is_empty())).cloned()
}

#[derive(Default)]
struct Hardware {
    maker: String,
    model: String,
    serial: String,
    cpu: String,
    cores: usize,
    threads: usize,
    board: String,
    memory: Vec<Value>,
    drives: Vec<Value>,
    gpus: Vec<Value>,
}

fn collect() -> Value {
    let mut hw = Hardware::default();
    let mut sys = hbb_common::sysinfo::System::new();
    sys.refresh_cpu();
    hw.cpu = sys.cpus().first().map(|c| clean(c.brand())).unwrap_or_default();
    hw.threads = sys.cpus().len();
    hw.cores = sys.physical_core_count().unwrap_or(0);
    platform_collect(&mut hw);
    to_json(hw)
}

fn to_json(hw: Hardware) -> Value {
    let mut out = Map::new();
    for (key, text) in [
        ("maker", hw.maker),
        ("model", hw.model),
        ("serial", hw.serial),
        ("cpu", hw.cpu),
        ("board", hw.board),
    ] {
        if !text.is_empty() {
            out.insert(key.into(), json!(text));
        }
    }
    if hw.cores > 0 {
        out.insert("cores".into(), json!(hw.cores));
    }
    if hw.threads > 0 {
        out.insert("threads".into(), json!(hw.threads));
    }
    if !hw.memory.is_empty() {
        out.insert("memory".into(), Value::Array(hw.memory.into_iter().take(MAX_MEMORY_MODULES).collect()));
    }
    if !hw.drives.is_empty() {
        out.insert("drives".into(), Value::Array(hw.drives.into_iter().take(MAX_DRIVES).collect()));
    }
    if !hw.gpus.is_empty() {
        out.insert("gpus".into(), Value::Array(hw.gpus.into_iter().take(MAX_GPUS).collect()));
    }
    Value::Object(out)
}

fn clean(raw: &str) -> String {
    let text: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let text = text.trim_matches(|c: char| c.is_control()).trim();
    let lower = text.to_ascii_lowercase();
    let lower = lower.trim_end_matches('.');
    const PLACEHOLDERS: [&str; 19] = [
        "to be filled by o.e.m",
        "default string",
        "system manufacturer",
        "system product name",
        "system serial number",
        "system version",
        "base board manufacturer",
        "base board product name",
        "not specified",
        "not applicable",
        "not available",
        "unknown",
        "none",
        "n/a",
        "o.e.m",
        "oem",
        "empty",
        "0123456789",
        "123456789",
    ];
    if text.is_empty()
        || PLACEHOLDERS.contains(&lower)
        || (text.len() > 1 && text.chars().all(|c| c == text.chars().next().unwrap_or('0')))
    {
        return String::new();
    }
    text.chars().take(MAX_TEXT).collect()
}

fn joined(first: &str, second: &str) -> String {
    if first.is_empty() {
        return second.to_string();
    }
    if second.is_empty() || second.to_ascii_lowercase().starts_with(&first.to_ascii_lowercase()) {
        return if second.is_empty() { first.to_string() } else { second.to_string() };
    }
    format!("{first} {second}")
}

fn computer_model(maker: &str, product: &str, version: &str) -> String {
    if maker.to_ascii_lowercase().starts_with("lenovo") && !version.is_empty() {
        return joined(version, product);
    }
    product.to_string()
}

fn memory_module(slot: &str, size_mb: u64, kind: &str, speed: u64, maker: &str, part: &str) -> Value {
    let mut m = Map::new();
    if !slot.is_empty() {
        m.insert("slot".into(), json!(slot));
    }
    if size_mb > 0 {
        m.insert("size_mb".into(), json!(size_mb));
    }
    if !kind.is_empty() {
        m.insert("type".into(), json!(kind));
    }
    if speed > 0 {
        m.insert("speed_mts".into(), json!(speed));
    }
    if !maker.is_empty() {
        m.insert("maker".into(), json!(maker));
    }
    if !part.is_empty() {
        m.insert("part".into(), json!(part));
    }
    Value::Object(m)
}

fn drive(model: &str, size_bytes: u64, bus: &str) -> Option<Value> {
    if size_bytes == 0 && model.is_empty() {
        return None;
    }
    let mut d = Map::new();
    if !model.is_empty() {
        d.insert("model".into(), json!(model));
    }
    if size_bytes > 0 {
        d.insert("size_gb".into(), json!((size_bytes as f64 / 1e9).round() as u64));
    }
    if !bus.is_empty() {
        d.insert("bus".into(), json!(bus));
    }
    Some(Value::Object(d))
}

fn gpu(model: &str, memory_mb: u64, cores: u64) -> Option<Value> {
    let model = clean(model);
    if model.is_empty() {
        return None;
    }
    let mut g = Map::new();
    g.insert("model".into(), json!(model));
    if memory_mb > 0 {
        g.insert("memory_mb".into(), json!(memory_mb));
    }
    if cores > 0 {
        g.insert("cores".into(), json!(cores));
    }
    Some(Value::Object(g))
}

struct SmbiosEntry<'a> {
    kind: u8,
    data: &'a [u8],
    strings: Vec<&'a [u8]>,
}

impl SmbiosEntry<'_> {
    fn byte(&self, offset: usize) -> Option<u8> {
        self.data.get(offset).copied()
    }

    fn word(&self, offset: usize) -> Option<u16> {
        Some(u16::from_le_bytes([*self.data.get(offset)?, *self.data.get(offset + 1)?]))
    }

    fn dword(&self, offset: usize) -> Option<u32> {
        let b = self.data.get(offset..offset + 4)?;
        Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn text(&self, offset: usize) -> String {
        match self.byte(offset) {
            Some(index) if index > 0 => self
                .strings
                .get(index as usize - 1)
                .map(|s| clean(&String::from_utf8_lossy(s)))
                .unwrap_or_default(),
            _ => String::new(),
        }
    }
}

fn smbios_entries(table: &[u8]) -> Vec<SmbiosEntry<'_>> {
    let mut entries = Vec::new();
    let mut at = 0;
    while at + 4 <= table.len() {
        let kind = table[at];
        let len = table[at + 1] as usize;
        if len < 4 || at + len > table.len() {
            break;
        }
        let data = &table[at..at + len];
        let mut cursor = at + len;
        let mut strings = Vec::new();
        loop {
            let Some(nul) = table.get(cursor..).and_then(|rest| rest.iter().position(|&b| b == 0)) else {
                return entries;
            };
            if nul == 0 {
                cursor += 1;
                if strings.is_empty() && table.get(cursor) == Some(&0) {
                    cursor += 1;
                }
                break;
            }
            strings.push(&table[cursor..cursor + nul]);
            cursor += nul + 1;
        }
        if kind == 127 {
            break;
        }
        entries.push(SmbiosEntry { kind, data, strings });
        at = cursor;
    }
    entries
}

fn memory_type(code: u8) -> &'static str {
    match code {
        0x12 => "DDR",
        0x13 => "DDR2",
        0x18 => "DDR3",
        0x1A => "DDR4",
        0x1B => "LPDDR",
        0x1C => "LPDDR2",
        0x1D => "LPDDR3",
        0x1E => "LPDDR4",
        0x22 => "DDR5",
        0x23 => "LPDDR5",
        _ => "",
    }
}

fn apply_smbios(hw: &mut Hardware, table: &[u8]) {
    for entry in smbios_entries(table) {
        match entry.kind {
            1 => {
                hw.maker = entry.text(0x04);
                hw.model = computer_model(&hw.maker, &entry.text(0x05), &entry.text(0x06));
                hw.serial = entry.text(0x07);
            }
            2 if hw.board.is_empty() => {
                hw.board = joined(&entry.text(0x04), &entry.text(0x05));
            }
            4 if hw.cpu.is_empty() => {
                hw.cpu = entry.text(0x10);
            }
            17 => {
                let size_mb = match entry.word(0x0C) {
                    None | Some(0) => continue,
                    Some(0xFFFF) => 0,
                    Some(0x7FFF) => entry.dword(0x1C).map_or(0, |mb| (mb & 0x7FFF_FFFF) as u64),
                    Some(size) if size & 0x8000 != 0 => (size & 0x7FFF) as u64 / 1024,
                    Some(size) => size as u64,
                };
                let speed = match entry.word(0x20) {
                    Some(s) if s > 0 && s != 0xFFFF => s,
                    _ => entry.word(0x15).filter(|&s| s != 0xFFFF).unwrap_or(0),
                };
                let slot = entry.text(0x10);
                let slot = if slot.is_empty() { entry.text(0x11) } else { slot };
                hw.memory.push(memory_module(
                    &slot,
                    size_mb,
                    memory_type(entry.byte(0x12).unwrap_or(0)),
                    speed as u64,
                    &entry.text(0x17),
                    &entry.text(0x1A),
                ));
            }
            _ => {}
        }
    }
}

#[cfg(windows)]
fn platform_collect(hw: &mut Hardware) {
    if let Some(table) = windows_smbios() {
        apply_smbios(hw, &table);
    }
    hw.gpus = windows_gpus();
    let unfinished_read = hbb_common::config::Config::path("HardwareReadUnfinished");
    if unfinished_read.exists() {
        hbb_common::log::warn!("Drive models stay off: the system stopped during an earlier drive read");
        return;
    }
    if std::fs::File::create(&unfinished_read).and_then(|f| f.sync_all()).is_err() {
        return;
    }
    hw.drives = windows_drives();
    let _ = std::fs::remove_file(&unfinished_read);
}

#[cfg(windows)]
fn windows_smbios() -> Option<Vec<u8>> {
    use winapi::um::sysinfoapi::GetSystemFirmwareTable;
    let provider = u32::from_be_bytes(*b"RSMB");
    let size = unsafe { GetSystemFirmwareTable(provider, 0, std::ptr::null_mut(), 0) };
    if size < 8 {
        return None;
    }
    let mut buf = vec![0u8; size as usize];
    let got = unsafe { GetSystemFirmwareTable(provider, 0, buf.as_mut_ptr() as _, size) } as usize;
    if got < 8 || got > buf.len() {
        return None;
    }
    let len = u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]) as usize;
    buf.get(8..8 + len.min(got - 8)).map(|t| t.to_vec())
}

#[cfg(windows)]
fn wide_text(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

#[cfg(windows)]
fn windows_gpus() -> Vec<Value> {
    unsafe { kernel_gpus() }.unwrap_or_else(display_device_gpus)
}

#[cfg(windows)]
unsafe fn kernel_gpus() -> Option<Vec<Value>> {
    use windows::Wdk::Graphics::Direct3D::*;
    use windows::Win32::Foundation::NTSTATUS;
    type EnumAdapters = unsafe extern "system" fn(*mut D3DKMT_ENUMADAPTERS2) -> NTSTATUS;
    type QueryAdapterInfo = unsafe extern "system" fn(*mut D3DKMT_QUERYADAPTERINFO) -> NTSTATUS;
    type CloseAdapter = unsafe extern "system" fn(*const D3DKMT_CLOSEADAPTER) -> NTSTATUS;
    const SOFTWARE_DEVICE: u32 = 1 << 2;
    const INDIRECT_DISPLAY_DEVICE: u32 = 1 << 6;
    const COMPUTE_ONLY: u32 = 1 << 11;
    let gdi = hbb_common::libloading::Library::new("gdi32.dll").ok()?;
    let enum_adapters = gdi.get::<EnumAdapters>(b"D3DKMTEnumAdapters2\0").ok()?;
    let query_info = gdi.get::<QueryAdapterInfo>(b"D3DKMTQueryAdapterInfo\0").ok()?;
    let close_adapter = gdi.get::<CloseAdapter>(b"D3DKMTCloseAdapter\0").ok()?;
    let mut list = D3DKMT_ENUMADAPTERS2::default();
    if enum_adapters(&mut list).is_err() {
        return None;
    }
    let mut adapters = vec![D3DKMT_ADAPTERINFO::default(); list.NumAdapters as usize];
    list.pAdapters = adapters.as_mut_ptr();
    if enum_adapters(&mut list).is_err() {
        return None;
    }
    adapters.truncate(list.NumAdapters as usize);
    let query = |adapter: u32, kind: KMTQUERYADAPTERINFOTYPE, out: *mut core::ffi::c_void, size: usize| {
        let mut info = D3DKMT_QUERYADAPTERINFO {
            hAdapter: adapter,
            Type: kind,
            pPrivateDriverData: out,
            PrivateDriverDataSize: size as u32,
        };
        query_info(&mut info).is_ok()
    };
    let mut gpus = Vec::new();
    for adapter in &adapters {
        let mut kind = D3DKMT_ADAPTERTYPE::default();
        let skip = query(
            adapter.hAdapter,
            KMTQAITYPE_ADAPTERTYPE,
            &mut kind as *mut D3DKMT_ADAPTERTYPE as _,
            std::mem::size_of::<D3DKMT_ADAPTERTYPE>(),
        ) && kind.Anonymous.Value & (SOFTWARE_DEVICE | INDIRECT_DISPLAY_DEVICE | COMPUTE_ONLY) != 0;
        let mut names = D3DKMT_ADAPTERREGISTRYINFO::default();
        if !skip
            && query(
                adapter.hAdapter,
                KMTQAITYPE_ADAPTERREGISTRYINFO,
                &mut names as *mut D3DKMT_ADAPTERREGISTRYINFO as _,
                std::mem::size_of::<D3DKMT_ADAPTERREGISTRYINFO>(),
            )
        {
            let mut sizes = D3DKMT_SEGMENTSIZEINFO::default();
            let dedicated = if query(
                adapter.hAdapter,
                KMTQAITYPE_GETSEGMENTSIZE,
                &mut sizes as *mut D3DKMT_SEGMENTSIZEINFO as _,
                std::mem::size_of::<D3DKMT_SEGMENTSIZEINFO>(),
            ) {
                sizes.DedicatedVideoMemorySize / 1_048_576
            } else {
                0
            };
            gpus.extend(gpu(&wide_text(&names.AdapterString), dedicated, 0));
        }
        let _ = close_adapter(&D3DKMT_CLOSEADAPTER { hAdapter: adapter.hAdapter });
    }
    Some(gpus)
}

#[cfg(windows)]
fn display_device_gpus() -> Vec<Value> {
    use windows::core::PCWSTR;
    use windows::Win32::Graphics::Gdi::{
        EnumDisplayDevicesW, DISPLAY_DEVICEW, DISPLAY_DEVICE_MIRRORING_DRIVER, DISPLAY_DEVICE_RDPUDD, DISPLAY_DEVICE_REMOTE,
    };
    let mut names: Vec<String> = Vec::new();
    for index in 0..32 {
        let mut device = DISPLAY_DEVICEW { cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32, ..Default::default() };
        if !unsafe { EnumDisplayDevicesW(PCWSTR::null(), index, &mut device, 0) }.as_bool() {
            break;
        }
        if device.StateFlags.0 & (DISPLAY_DEVICE_MIRRORING_DRIVER.0 | DISPLAY_DEVICE_RDPUDD.0 | DISPLAY_DEVICE_REMOTE.0) != 0 {
            continue;
        }
        let name = clean(&wide_text(&device.DeviceString));
        if !name.is_empty() && !names.contains(&name) {
            names.push(name);
        }
    }
    names.iter().filter_map(|name| gpu(name, 0, 0)).collect()
}

#[cfg(windows)]
fn windows_drives() -> Vec<Value> {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    let mut drives = Vec::new();
    for n in 0..MAX_DRIVES as u32 {
        let path: Vec<u16> = format!("\\\\.\\PhysicalDrive{n}").encode_utf16().chain(Some(0)).collect();
        unsafe {
            let Ok(handle) = CreateFileW(
                PCWSTR(path.as_ptr()),
                0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES(0),
                None,
            ) else {
                continue;
            };
            if let Some(found) = windows_drive(handle) {
                drives.push(found);
            }
            let _ = CloseHandle(handle);
        }
    }
    drives
}

#[cfg(windows)]
unsafe fn windows_drive(handle: windows::Win32::Foundation::HANDLE) -> Option<Value> {
    use windows::Win32::Storage::FileSystem::{
        BusTypeAta, BusTypeFileBackedVirtual, BusTypeMmc, BusTypeNvme, BusTypeRAID, BusTypeSas, BusTypeSata,
        BusTypeScsi, BusTypeSd, BusTypeSpaces, BusTypeUsb, BusTypeVirtual,
    };
    use windows::Win32::System::Ioctl::{
        PropertyStandardQuery, StorageDeviceProperty, DISK_GEOMETRY_EX, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX,
        STORAGE_DEVICE_DESCRIPTOR, STORAGE_PROPERTY_QUERY,
    };
    use windows::Win32::System::IO::DeviceIoControl;
    #[repr(C)]
    struct Reply {
        descriptor: STORAGE_DEVICE_DESCRIPTOR,
        strings: [u8; 1024],
    }
    let query = STORAGE_PROPERTY_QUERY {
        PropertyId: StorageDeviceProperty,
        QueryType: PropertyStandardQuery,
        ..Default::default()
    };
    let mut reply: Reply = std::mem::zeroed();
    let returned = crate::dashboard::storage_query(handle, &query, &mut reply)?;
    let d = &reply.descriptor;
    let bus = d.BusType;
    if d.RemovableMedia
        ||[BusTypeUsb, BusTypeSd, BusTypeMmc, BusTypeVirtual, BusTypeFileBackedVirtual, BusTypeSpaces].contains(&bus)
    {
        return None;
    }
    let base = &reply as *const Reply as *const u8;
    let limit = returned.min(std::mem::size_of::<Reply>());
    let text_at = |offset: u32| -> String {
        let offset = offset as usize;
        if offset == 0 || offset >= limit {
            return String::new();
        }
        let bytes = std::slice::from_raw_parts(base.add(offset), limit - offset);
        let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
        clean(&String::from_utf8_lossy(&bytes[..end]))
    };
    let vendor = text_at(d.VendorIdOffset);
    let product = text_at(d.ProductIdOffset);
    let vendor = if ["ata", "nvme", "scsi"].contains(&vendor.to_ascii_lowercase().as_str()) {
        String::new()
    } else {
        vendor
    };
    #[repr(C)]
    struct Geometry {
        geometry: DISK_GEOMETRY_EX,
        extra: [u8; 256],
    }
    let mut geometry: Geometry = std::mem::zeroed();
    let mut got = 0u32;
    let size = DeviceIoControl(
        handle,
        IOCTL_DISK_GET_DRIVE_GEOMETRY_EX,
        None,
        0,
        Some(&mut geometry as *mut Geometry as *mut core::ffi::c_void),
        std::mem::size_of::<Geometry>() as u32,
        Some(&mut got),
        None,
    )
    .ok()
    .map_or(0, |_| geometry.geometry.DiskSize.max(0) as u64);
    let bus_name = match bus {
        b if b == BusTypeNvme => "NVMe",
        b if b == BusTypeSata => "SATA",
        b if b == BusTypeAta => "ATA",
        b if b == BusTypeSas => "SAS",
        b if b == BusTypeScsi => "SCSI",
        b if b == BusTypeRAID => "RAID",
        _ => "",
    };
    drive(&joined(&vendor, &product), size, bus_name)
}

#[cfg(target_os = "macos")]
fn platform_collect(hw: &mut Hardware) {
    let Ok(output) = std::process::Command::new("/usr/sbin/system_profiler")
        .args([
            "-json",
            "SPHardwareDataType",
            "SPMemoryDataType",
            "SPNVMeDataType",
            "SPSerialATADataType",
            "SPDisplaysDataType",
        ])
        .output()
    else {
        return;
    };
    let Ok(report) = serde_json::from_slice::<Value>(&output.stdout) else {
        return;
    };
    apply_mac_report(hw, &report);
}

#[cfg(target_os = "macos")]
fn apply_mac_report(hw: &mut Hardware, report: &Value) {
    let text = |v: &Value, key: &str| clean(v.get(key).and_then(Value::as_str).unwrap_or(""));
    if let Some(info) = report["SPHardwareDataType"].get(0) {
        hw.maker = "Apple".into();
        let name = text(info, "machine_name");
        let identifier = text(info, "machine_model");
        hw.model = match (name.is_empty(), identifier.is_empty()) {
            (false, false) => format!("{name} ({identifier})"),
            (false, true) => name,
            _ => identifier,
        };
        hw.serial = text(info, "serial_number");
        if hw.cpu.is_empty() {
            hw.cpu = text(info, "chip_type");
        }
    }
    for bank in report["SPMemoryDataType"].as_array().into_iter().flatten() {
        match bank.get("_items").and_then(Value::as_array) {
            Some(items) => {
                for item in items {
                    let size = mac_size_mb(&text(item, "dimm_size"));
                    if size == 0 {
                        continue;
                    }
                    hw.memory.push(memory_module(
                        &text(item, "_name"),
                        size,
                        &text(item, "dimm_type"),
                        leading_number(&text(item, "dimm_speed")),
                        &mac_hex_text(&text(item, "dimm_manufacturer")),
                        &mac_hex_text(&text(item, "dimm_part_number")),
                    ));
                }
            }
            None => {
                let size = mac_size_mb(&text(bank, "SPMemoryDataType"));
                if size > 0 {
                    hw.memory.push(memory_module(
                        "",
                        size,
                        &text(bank, "dimm_type"),
                        0,
                        &mac_hex_text(&text(bank, "dimm_manufacturer")),
                        "",
                    ));
                }
            }
        }
    }
    for (section, bus) in [("SPNVMeDataType", "NVMe"), ("SPSerialATADataType", "SATA")] {
        for controller in report[section].as_array().into_iter().flatten() {
            for item in controller["_items"].as_array().into_iter().flatten() {
                let size = item.get("size_in_bytes").and_then(Value::as_u64).unwrap_or(0);
                if size == 0 {
                    continue;
                }
                let model = text(item, "device_model");
                let model = if model.is_empty() { text(item, "_name") } else { model };
                hw.drives.extend(drive(&model, size, bus));
            }
        }
    }
    for item in report["SPDisplaysDataType"].as_array().into_iter().flatten() {
        let model = text(item, "sppci_model");
        let model = if model.is_empty() { text(item, "_name") } else { model };
        let cores = text(item, "sppci_cores").parse::<u64>().unwrap_or(0);
        hw.gpus.extend(gpu(&model, mac_size_mb(&text(item, "spdisplays_vram")), cores));
    }
}

#[cfg(target_os = "macos")]
fn leading_number(text: &str) -> u64 {
    text.split_whitespace().next().and_then(|n| n.parse::<f64>().ok()).map_or(0, |n| n.round() as u64)
}

#[cfg(target_os = "macos")]
fn mac_size_mb(text: &str) -> u64 {
    let mut parts = text.split_whitespace();
    let (Some(number), Some(unit)) = (parts.next().and_then(|n| n.parse::<f64>().ok()), parts.next()) else {
        return 0;
    };
    let mb = match unit.to_ascii_uppercase().as_str() {
        "TB" => number * 1024.0 * 1024.0,
        "GB" => number * 1024.0,
        "MB" => number,
        _ => 0.0,
    };
    mb.round() as u64
}

#[cfg(target_os = "macos")]
fn mac_hex_text(text: &str) -> String {
    let Some(hex) = text.strip_prefix("0x").filter(|h| h.len() % 2 == 0 && h.len() > 4) else {
        return text.to_string();
    };
    let bytes: Option<Vec<u8>> = (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).ok())
        .collect();
    match bytes {
        Some(b) if b.iter().all(|&c| c == 0 || (0x20..0x7F).contains(&c)) => {
            clean(&String::from_utf8_lossy(&b).replace('\0', ""))
        }
        _ => text.to_string(),
    }
}

#[cfg(target_os = "linux")]
fn platform_collect(hw: &mut Hardware) {
    if let Ok(table) = std::fs::read("/sys/firmware/dmi/tables/DMI") {
        apply_smbios(hw, &table);
    }
    let dmi = |name: &str| {
        std::fs::read_to_string(format!("/sys/class/dmi/id/{name}"))
            .map(|s| clean(&s))
            .unwrap_or_default()
    };
    if hw.maker.is_empty() {
        hw.maker = dmi("sys_vendor");
    }
    if hw.model.is_empty() {
        hw.model = computer_model(&hw.maker, &dmi("product_name"), &dmi("product_version"));
    }
    if hw.serial.is_empty() {
        hw.serial = dmi("product_serial");
    }
    if hw.board.is_empty() {
        hw.board = joined(&dmi("board_vendor"), &dmi("board_name"));
    }
    hw.drives = linux_drives();
    hw.gpus = linux_gpus();
}

#[cfg(target_os = "linux")]
fn linux_gpus() -> Vec<Value> {
    let read = |path: &std::path::Path| std::fs::read_to_string(path).map(|s| s.trim().to_string()).unwrap_or_default();
    let pci_ids = ["/usr/share/hwdata/pci.ids", "/usr/share/misc/pci.ids", "/usr/share/pci.ids"]
        .iter()
        .find_map(|path| std::fs::read_to_string(path).ok());
    let mut addresses: Vec<String> = std::fs::read_dir("/sys/bus/pci/devices")
        .map(|dir| dir.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect())
        .unwrap_or_default();
    addresses.sort();
    let mut gpus = Vec::new();
    for address in addresses {
        let dir = std::path::Path::new("/sys/bus/pci/devices").join(&address);
        if !read(&dir.join("class")).starts_with("0x03") {
            continue;
        }
        let id = |name: &str| u16::from_str_radix(read(&dir.join(name)).trim_start_matches("0x"), 16).ok();
        let (Some(vendor), Some(device)) = (id("vendor"), id("device")) else {
            continue;
        };
        let nvidia_info = read(&std::path::Path::new("/proc/driver/nvidia/gpus").join(&address).join("information"));
        let model = nvidia_info
            .lines()
            .find_map(|line| line.strip_prefix("Model:"))
            .map(|m| m.trim().to_string())
            .or_else(|| pci_name(pci_ids.as_deref().unwrap_or(""), vendor, device))
            .unwrap_or_default();
        let memory_mb = read(&dir.join("mem_info_vram_total")).parse::<u64>().unwrap_or(0) / 1_048_576;
        gpus.extend(gpu(&model, memory_mb, 0));
    }
    gpus
}

#[cfg(any(target_os = "linux", test))]
fn pci_name(ids: &str, vendor: u16, device: u16) -> Option<String> {
    let vendor_hex = format!("{vendor:04x}");
    let device_hex = format!("{device:04x}");
    let mut vendor_name: Option<&str> = None;
    let mut device_name: Option<&str> = None;
    for line in ids.lines() {
        if line.starts_with('#') || line.is_empty() {
            continue;
        }
        if vendor_name.is_none() {
            vendor_name = line.strip_prefix(&vendor_hex).and_then(|rest| rest.strip_prefix("  ")).map(str::trim);
            continue;
        }
        if !line.starts_with('\t') {
            break;
        }
        if let Some(name) = line.strip_prefix('\t').and_then(|l| l.strip_prefix(&device_hex)).and_then(|rest| rest.strip_prefix("  ")) {
            device_name = Some(name.trim());
            break;
        }
    }
    let short = match vendor {
        0x10de => "NVIDIA",
        0x1002 => "AMD",
        0x8086 => "Intel",
        0x1a03 => "ASPEED",
        0x1234 => "QEMU",
        0x102b => "Matrox",
        0x15ad => "VMware",
        0x1af4 | 0x1b36 => "Red Hat",
        0x1414 => "Microsoft",
        0x80ee => "VirtualBox",
        _ => vendor_name?,
    };
    let Some(name) = device_name else {
        return Some(short.to_string());
    };
    let name = match (name.rfind('['), name.ends_with(']')) {
        (Some(open), true) => &name[open + 1..name.len() - 1],
        _ => name,
    };
    Some(joined(short, name))
}

#[cfg(target_os = "linux")]
fn linux_drives() -> Vec<Value> {
    const SKIP: [&str; 9] = ["loop", "ram", "zram", "dm-", "md", "sr", "fd", "nbd", "zd"];
    let read = |path: &std::path::Path| std::fs::read_to_string(path).map(|s| s.trim().to_string()).unwrap_or_default();
    let mut names: Vec<String> = std::fs::read_dir("/sys/block")
        .map(|dir| dir.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect())
        .unwrap_or_default();
    names.sort();
    let mut drives = Vec::new();
    for name in names {
        if SKIP.iter().any(|p| name.starts_with(p)) || name.contains("boot") || name.contains("rpmb") {
            continue;
        }
        let dir = std::path::Path::new("/sys/block").join(&name);
        if read(&dir.join("removable")) == "1" {
            continue;
        }
        let target = std::fs::canonicalize(&dir).map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
        if target.contains("/usb") {
            continue;
        }
        let sectors: u64 = read(&dir.join("size")).parse().unwrap_or(0);
        let model = clean(&read(&dir.join("device/model")));
        let model = if model.is_empty() { clean(&read(&dir.join("device/name"))) } else { model };
        let vendor = clean(&read(&dir.join("device/vendor")));
        let vendor = if vendor.eq_ignore_ascii_case("ata") || vendor.starts_with("0x") { String::new() } else { vendor };
        let bus = if name.starts_with("nvme") {
            "NVMe"
        } else if name.starts_with("mmcblk") {
            "eMMC"
        } else if target.contains("/ata") {
            "SATA"
        } else if name.starts_with("vd") {
            "Virtio"
        } else {
            ""
        };
        drives.extend(drive(&joined(&vendor, &model), sectors.saturating_mul(512), bus));
    }
    drives
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
fn platform_collect(_hw: &mut Hardware) {}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(kind: u8, formatted: &[u8], strings: &[&str]) -> Vec<u8> {
        let mut out = vec![kind, (formatted.len() + 4) as u8, 0, 0];
        out.extend_from_slice(formatted);
        if strings.is_empty() {
            out.extend_from_slice(&[0, 0]);
        }
        for s in strings {
            out.extend_from_slice(s.as_bytes());
            out.push(0);
        }
        if !strings.is_empty() {
            out.push(0);
        }
        out
    }

    #[test]
    fn reads_system_board_and_memory_from_smbios() {
        let mut table = entry(1, &[1, 2, 3, 4], &["LENOVO", "20W0CTO1WW", "ThinkPad T14 Gen 2i", "PF0EXAMPLE"]);
        table.extend(entry(2, &[1, 2, 0, 0], &["LENOVO", "20W0CTO1WW"]));
        let mut module = vec![0u8; 0x22 - 4];
        module[0x0C - 4] = 0x00;
        module[0x0D - 4] = 0x40;
        module[0x10 - 4] = 1;
        module[0x12 - 4] = 0x1A;
        module[0x15 - 4] = 0x80;
        module[0x16 - 4] = 0x0C;
        module[0x17 - 4] = 2;
        module[0x1A - 4] = 3;
        table.extend(entry(17, &module, &["DIMM 0", "Samsung", "M471A2K43EB1-CWE"]));
        let mut empty_slot = vec![0u8; 0x22 - 4];
        empty_slot[0x10 - 4] = 1;
        table.extend(entry(17, &empty_slot, &["DIMM 1"]));
        table.extend(entry(127, &[], &[]));
        let mut hw = Hardware::default();
        apply_smbios(&mut hw, &table);
        assert_eq!(hw.maker, "LENOVO");
        assert_eq!(hw.model, "ThinkPad T14 Gen 2i 20W0CTO1WW");
        assert_eq!(hw.serial, "PF0EXAMPLE");
        assert_eq!(hw.board, "LENOVO 20W0CTO1WW");
        assert_eq!(
            Value::Array(hw.memory),
            json!([{ "slot": "DIMM 0", "size_mb": 16384, "type": "DDR4", "speed_mts": 3200, "maker": "Samsung", "part": "M471A2K43EB1-CWE" }])
        );
    }

    #[test]
    fn drops_placeholder_text() {
        assert_eq!(clean("To Be Filled By O.E.M."), "");
        assert_eq!(clean("Default string"), "");
        assert_eq!(clean("00000000"), "");
        assert_eq!(clean("  Dell   Inc. "), "Dell Inc.");
        assert_eq!(clean("A"), "A");
    }

    #[test]
    fn names_graphics_cards_from_pci_ids() {
        let ids = "# comment\n\
            1002  Advanced Micro Devices, Inc. [AMD/ATI]\n\
            \t73bf  Navi 21 [Radeon RX 6800/6800 XT / 6900 XT]\n\
            \t\t1002 0e3a  Radeon RX 6900 XT\n\
            10de  NVIDIA Corporation\n\
            \t1c82  GP107 [GeForce GTX 1050 Ti]\n\
            \t2206  GA102 [GeForce RTX 3080]\n\
            1234  Technical Corp.\n\
            \t1111  QEMU Virtual Video Controller\n\
            8086  Intel Corporation\n\
            \t5916  HD Graphics 620\n\
            \t9bc5  CometLake-S GT2 [UHD Graphics 630]\n";
        assert_eq!(pci_name(ids, 0x10de, 0x2206).as_deref(), Some("NVIDIA GeForce RTX 3080"));
        assert_eq!(pci_name(ids, 0x1002, 0x73bf).as_deref(), Some("AMD Radeon RX 6800/6800 XT / 6900 XT"));
        assert_eq!(pci_name(ids, 0x8086, 0x9bc5).as_deref(), Some("Intel UHD Graphics 630"));
        assert_eq!(pci_name(ids, 0x8086, 0x5916).as_deref(), Some("Intel HD Graphics 620"));
        assert_eq!(pci_name(ids, 0x1234, 0x1111).as_deref(), Some("QEMU Virtual Video Controller"));
        assert_eq!(pci_name(ids, 0x1002, 0x150e).as_deref(), Some("AMD"));
        assert_eq!(pci_name(ids, 0x1b36, 0x0100).as_deref(), Some("Red Hat"));
        assert_eq!(pci_name("", 0x10de, 0x2206).as_deref(), Some("NVIDIA"));
        assert_eq!(pci_name(ids, 0xabcd, 0x0001), None);
    }

    #[test]
    fn graphics_card_entries_skip_empty_names() {
        assert_eq!(gpu("NVIDIA GeForce RTX 3060", 12288, 0), Some(json!({ "model": "NVIDIA GeForce RTX 3060", "memory_mb": 12288 })));
        assert_eq!(gpu("Apple M2 Pro", 0, 19), Some(json!({ "model": "Apple M2 Pro", "cores": 19 })));
        assert_eq!(gpu("  ", 4096, 0), None);
        let mut hw = Hardware::default();
        hw.gpus = (0..10).filter_map(|n| gpu(&format!("GPU {n}"), 0, 0)).collect();
        assert_eq!(to_json(hw)["gpus"].as_array().map(Vec::len), Some(MAX_GPUS));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn reads_graphics_from_mac_report() {
        let report = json!({
            "SPDisplaysDataType": [
                { "_name": "Apple M2 Pro", "sppci_model": "Apple M2 Pro", "sppci_cores": "19", "sppci_device_type": "spdisplays_gpu" },
                { "_name": "Intel UHD Graphics 630", "sppci_model": "Intel UHD Graphics 630", "spdisplays_vram_shared": "1536 MB" },
                { "_name": "AMD Radeon Pro 5500M", "sppci_model": "AMD Radeon Pro 5500M", "spdisplays_vram": "4 GB" }
            ]
        });
        let mut hw = Hardware::default();
        apply_mac_report(&mut hw, &report);
        assert_eq!(
            Value::Array(hw.gpus),
            json!([
                { "model": "Apple M2 Pro", "cores": 19 },
                { "model": "Intel UHD Graphics 630" },
                { "model": "AMD Radeon Pro 5500M", "memory_mb": 4096 }
            ])
        );
    }
}
