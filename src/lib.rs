#![recursion_limit = "256"]
mod keyboard;
/// cbindgen:ignore
pub mod platform;
mod rendezvous_ws;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub use platform::{
    get_cursor, get_cursor_data, get_cursor_pos, get_focused_display, start_os_service,
};
/// cbindgen:ignore
mod server;
pub use self::server::*;
mod client;
mod lan;
mod rendezvous_mediator;
pub use self::rendezvous_mediator::*;
pub mod site_switch;
/// cbindgen:ignore
pub mod common;
pub mod ipc;
#[cfg(not(any(target_os = "android", target_os = "ios", feature = "flutter")))]
pub mod ui;
#[cfg(not(any(target_os = "android", target_os = "ios", feature = "flutter")))]
mod kvm;
mod version;
pub use version::*;
#[cfg(feature = "fips")]
pub mod fips;
#[cfg(any(target_os = "android", target_os = "ios", feature = "flutter"))]
mod bridge_generated;
#[cfg(any(target_os = "android", target_os = "ios", feature = "flutter"))]
pub mod flutter;
#[cfg(any(target_os = "android", target_os = "ios", feature = "flutter"))]
pub mod flutter_ffi;
use common::*;
mod auth_2fa;
#[cfg(not(target_os = "ios"))]
mod clipboard;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub mod core_main;
mod lang;
#[cfg(windows)]
mod low_memory;
#[cfg(windows)]
#[global_allocator]
static ALLOCATOR: low_memory::PatientAllocator = low_memory::PatientAllocator;
#[cfg(windows)]
mod send_file;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
mod port_forward;

#[cfg(not(any(target_os = "android", target_os = "ios")))]
mod tray;

#[cfg(not(any(target_os = "android", target_os = "ios")))]
mod whiteboard;

pub mod dashboard;
pub mod power;
pub mod dashboard_devices;
pub mod desk;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
mod hardware;
mod ip_config;
#[cfg(not(any(target_os = "android", target_os = "ios", feature = "flutter")))]
pub mod invite_file;
#[cfg(target_os = "android")]
pub mod mcp_android;
mod rendezvous_messages;
mod turn_client;
pub mod session_network;
pub mod share_link;
mod direct_probe;
mod lanes;
mod direct_rate;
mod tunnel_mux;
#[cfg(any(windows, target_os = "linux"))]
mod usb_share;
mod port_map;
mod ui_cm_interface;
mod ui_interface;
mod ui_session_interface;
mod view_style;
pub mod drop_history;
pub mod session_history;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
mod log_scrub;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub mod support_logs;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub mod avatar_link;
#[cfg(not(any(target_os = "android", target_os = "ios", feature = "flutter")))]
pub mod invite_link;
#[cfg(not(target_os = "ios"))]
pub mod settings_file;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod device_link;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod settings_give_back;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub mod connections_file;

#[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd", target_os = "macos"))]
pub mod clipboard_file;

pub mod privacy_mode;

#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub mod mcp_server;

#[cfg(not(any(target_os = "android", target_os = "ios")))]
mod mcp_tools;

#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub mod local_activity;

#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub mod custom_update;

#[cfg(target_os = "macos")]
pub mod mac_update;

#[cfg(target_os = "macos")]
pub mod shared_mac;
#[cfg(target_os = "macos")]
pub mod shared_tickets;

#[cfg(target_os = "macos")]
pub mod service_signer;

#[cfg(target_os = "macos")]
pub mod login_window_watch;

#[cfg(windows)]
pub mod ocr_winrt;

#[cfg(windows)]
pub mod virtual_display_manager;

