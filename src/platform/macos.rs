// https://developer.apple.com/documentation/appkit/nscursor
// https://github.com/servo/core-foundation-rs
// https://github.com/rust-windowing/winit

use super::{CursorData, ResultType};
use cocoa::{
    appkit::{NSApp, NSApplication, NSApplicationActivationPolicy::*},
    base::{id, nil, BOOL, NO, YES},
    foundation::{NSDictionary, NSPoint, NSSize, NSString, NSUInteger},
};
use core_foundation::{
    array::{CFArrayGetCount, CFArrayGetValueAtIndex},
    dictionary::CFDictionaryRef,
    string::CFStringRef,
};
use core_graphics::{
    display::{kCGNullWindowID, kCGWindowListOptionOnScreenOnly, CGWindowListCopyWindowInfo},
    window::{kCGWindowName, kCGWindowOwnerPID},
};
use hbb_common::{
	anyhow::anyhow,
    bail, log,
    message_proto::{DisplayInfo, Resolution},
    sysinfo::{Pid, Process, ProcessRefreshKind, System},
};
use include_dir::{include_dir, Dir};
use hbb_common::config::{Config, Config2};
use hbb_common::tokio;
use objc::rc::autoreleasepool;
use objc::{class, msg_send, sel, sel_impl};
use scrap::{libc::c_void, quartz::ffi::*};
use std::path::PathBuf;

static PRIVILEGES_SCRIPTS_DIR: Dir =
    include_dir!("$CARGO_MANIFEST_DIR/src/platform/privileges_scripts");
static mut LATEST_SEED: i32 = 0;

extern "C" {
    fn CGSCurrentCursorSeed() -> i32;
    fn CGEventCreate(r: *const c_void) -> *const c_void;
    fn CGEventGetLocation(e: *const c_void) -> CGPoint;
    static kAXTrustedCheckOptionPrompt: CFStringRef;
    fn AXIsProcessTrustedWithOptions(options: CFDictionaryRef) -> BOOL;
    fn InputMonitoringAuthStatus(_: BOOL) -> BOOL;
    fn IsCanScreenRecording(_: BOOL) -> BOOL;
    fn MicrophoneAuthStatus() -> i32;
    fn RequestMicrophoneAccess();
    fn OnScreenWindowsJson() -> *mut std::os::raw::c_char;
    fn CanUseNewApiForScreenCaptureCheck() -> BOOL;
    fn PostEventAuthStatus() -> BOOL;
    fn MacCheckAdminAuthorization() -> BOOL;
    fn MacGetModeNum(display: u32, numModes: *mut u32) -> BOOL;
    fn MacGetModes(
        display: u32,
        widths: *mut u32,
        heights: *mut u32,
        hidpis: *mut BOOL,
        max: u32,
        numModes: *mut u32,
    ) -> BOOL;
    fn majorVersion() -> u32;
    fn DisableWindowRestoration();
    fn MacGetMode(display: u32, width: *mut u32, height: *mut u32) -> BOOL;
    fn MacSetMode(display: u32, width: u32, height: u32, tryHiDPI: bool) -> BOOL;
    fn MacSetBlockInput(on: bool) -> bool;
    fn MacPreciseSleepNanos(nanos: u64);
    fn proc_setpcontrol(control: i32) -> i32;
}

const PROC_SETPC_NONE: i32 = 0;
const PROC_FLAG_PC_THROTTLE: u32 = 0x200;
const PROC_FLAG_PC_SUSP: u32 = 0x400;
const PROC_FLAG_PC_KILL: u32 = 0x600;
const PROC_FLAG_PC_MASK: u32 = 0x600;

fn swap_exhaustion_action() -> Option<u32> {
    use hbb_common::libc;
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as i32;
    let read = unsafe {
        libc::proc_pidinfo(
            libc::getpid(),
            libc::PROC_PIDTBSDINFO,
            0,
            &mut info as *mut libc::proc_bsdinfo as *mut c_void,
            size,
        )
    };
    (read == size).then_some(info.pbi_flags & PROC_FLAG_PC_MASK)
}

fn swap_exhaustion_action_name(action: u32) -> &'static str {
    match action {
        PROC_FLAG_PC_THROTTLE => "throttle",
        PROC_FLAG_PC_SUSP => "pause",
        PROC_FLAG_PC_KILL => "quit",
        _ => "none",
    }
}

pub fn keep_running_when_swap_runs_out() {
    let Some(action) = swap_exhaustion_action() else {
        log::warn!("Could not read what macOS does to this process when swap runs out");
        return;
    };
    if action == 0 {
        return;
    }
    let result = unsafe { proc_setpcontrol(PROC_SETPC_NONE) };
    match swap_exhaustion_action() {
        Some(0) => log::info!(
            "When swap runs out macOS would {} this process; turned that off",
            swap_exhaustion_action_name(action)
        ),
        now => log::warn!(
            "When swap runs out macOS still would {} this process (result {}, now {:?})",
            swap_exhaustion_action_name(action),
            result,
            now.map(swap_exhaustion_action_name)
        ),
    }
}

pub fn precise_sleep(duration: std::time::Duration) {
    let nanos = duration.as_nanos().min(i64::MAX as u128) as u64;
    unsafe { MacPreciseSleepNanos(nanos) }
}

pub fn major_version() -> u32 {
    unsafe { majorVersion() }
}

pub fn disable_window_restoration() {
    unsafe { DisableWindowRestoration() }
}

pub fn is_process_trusted(prompt: bool) -> bool {
    autoreleasepool(|| unsafe_is_process_trusted(prompt))
}

fn unsafe_is_process_trusted(prompt: bool) -> bool {
    unsafe {
        let value = if prompt { YES } else { NO };
        let value: id = msg_send![class!(NSNumber), numberWithBool: value];
        let options = NSDictionary::dictionaryWithObject_forKey_(
            nil,
            value,
            kAXTrustedCheckOptionPrompt as _,
        );
        AXIsProcessTrustedWithOptions(options as _) == YES
    }
}

pub fn is_can_input_monitoring(prompt: bool) -> bool {
    unsafe {
        let value = if prompt { YES } else { NO };
        InputMonitoringAuthStatus(value) == YES
    }
}

const MICROPHONE_NOT_DETERMINED: i32 = 0;
const MICROPHONE_AUTHORIZED: i32 = 3;

pub fn is_microphone_authorized() -> bool {
    unsafe { MicrophoneAuthStatus() == MICROPHONE_AUTHORIZED }
}

pub fn microphone_access() -> &'static str {
    match unsafe { MicrophoneAuthStatus() } {
        MICROPHONE_AUTHORIZED => "allowed",
        MICROPHONE_NOT_DETERMINED => "undetermined",
        _ => "denied",
    }
}

pub fn request_microphone_access() {
    unsafe { RequestMicrophoneAccess() }
}

pub fn is_full_disk_access() -> bool {
    std::env::var_os("HOME").map_or(false, |home| {
        std::fs::File::open(PathBuf::from(home).join("Library/Application Support/com.apple.TCC/TCC.db")).is_ok()
    })
}

pub fn open_privacy_pane(pane: &str) {
    std::process::Command::new("open")
        .arg(format!("x-apple.systempreferences:com.apple.preference.security?{}", pane))
        .spawn()
        .ok();
}

pub fn on_screen_windows() -> Vec<serde_json::Value> {
    unsafe {
        let json = OnScreenWindowsJson();
        if json.is_null() {
            return vec![];
        }
        let windows = serde_json::from_slice(std::ffi::CStr::from_ptr(json).to_bytes()).unwrap_or_default();
        scrap::libc::free(json as _);
        windows
    }
}

pub fn is_can_screen_recording(prompt: bool) -> bool {
    autoreleasepool(|| unsafe_is_can_screen_recording(prompt))
}

// macOS >= 10.15
// https://stackoverflow.com/questions/56597221/detecting-screen-recording-settings-on-macos-catalina/
// remove just one app from all the permissions: tccutil reset All com.carriez.rustdesk
fn unsafe_is_can_screen_recording(prompt: bool) -> bool {
    // we got some report that we show no permission even after set it, so we try to use new api for screen recording check
    // the new api is only available on macOS >= 10.15, but on stackoverflow, some people said it works on >= 10.16 (crash on 10.15), 
    // but also some said it has bug on 10.16, so we just use it on 11.0.
    unsafe {
        if CanUseNewApiForScreenCaptureCheck() == YES {
            return IsCanScreenRecording(if prompt { YES } else { NO }) == YES;
        }
    }
    let mut can_record_screen: bool = false;
    unsafe {
        let our_pid: i32 = std::process::id() as _;
        let our_pid: id = msg_send![class!(NSNumber), numberWithInteger: our_pid];
        let window_list =
            CGWindowListCopyWindowInfo(kCGWindowListOptionOnScreenOnly, kCGNullWindowID);
        let n = CFArrayGetCount(window_list);
        let dock = NSString::alloc(nil).init_str("Dock");
        for i in 0..n {
            let w: id = CFArrayGetValueAtIndex(window_list, i) as _;
            let name: id = msg_send![w, valueForKey: kCGWindowName as id];
            if name.is_null() {
                continue;
            }
            let pid: id = msg_send![w, valueForKey: kCGWindowOwnerPID as id];
            let is_me: BOOL = msg_send![pid, isEqual: our_pid];
            if is_me == YES {
                continue;
            }
            let pid: i32 = msg_send![pid, intValue];
            let p: id = msg_send![
                class!(NSRunningApplication),
                runningApplicationWithProcessIdentifier: pid
            ];
            if p.is_null() {
                // ignore processes we don't have access to, such as WindowServer, which manages the windows named "Menubar" and "Backstop Menubar"
                continue;
            }
            let url: id = msg_send![p, executableURL];
            let exe_name: id = msg_send![url, lastPathComponent];
            if exe_name.is_null() {
                continue;
            }
            let is_dock: BOOL = msg_send![exe_name, isEqual: dock];
            if is_dock == YES {
                // ignore the Dock, which provides the desktop picture
                continue;
            }
            can_record_screen = true;
            break;
        }
    }
    if !can_record_screen && prompt {
        use scrap::{Capturer, Display};
        if let Ok(d) = Display::primary() {
            Capturer::new(d).ok();
        }
    }
    can_record_screen
}

pub fn install_service() -> bool {
    is_installed_daemon(false)
}

pub(crate) fn service_label() -> String {
    crate::get_full_name().replace(' ', "")
}

pub(crate) fn agent_plist_path() -> String {
    format!("/Library/LaunchAgents/{}_server.plist", service_label())
}

pub(crate) fn daemon_plist_path() -> String {
    format!("/Library/LaunchDaemons/{}_service.plist", service_label())
}

pub(crate) fn launchctl(args: &[&str]) -> bool {
    std::process::Command::new("/bin/launchctl")
        .args(args)
        .output()
        .map_or(false, |out| out.status.success())
}

pub(crate) fn gui_domain() -> String {
    format!("gui/{}", unsafe { hbb_common::libc::getuid() })
}

pub(crate) fn agent_label() -> String {
    format!("{}_server", service_label())
}

pub(crate) fn agent_target() -> String {
    format!("{}/{}", gui_domain(), agent_label())
}

pub(crate) fn daemon_target() -> String {
    format!("system/{}_service", service_label())
}

pub fn start_installed_agent() {
    let plist = agent_plist_path();
    if !std::path::Path::new(&plist).exists() {
        return;
    }
    let domain = gui_domain();
    let target = agent_target();
    let loaded = std::process::Command::new("launchctl")
        .args(["print", &target])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    let started = if loaded {
        std::process::Command::new("launchctl").args(["kickstart", &target]).status()
    } else {
        std::process::Command::new("launchctl").args(["bootstrap", &domain, &plist]).status()
    };
    log::info!("Installed service was not running, start requested (loaded before: {}): {:?}", loaded, started);
}

pub fn is_installed_daemon(prompt: bool) -> bool {
    let agent_plist_file = agent_plist_path();

	if !prompt {
        return crate::shared_mac::service_is_complete(
            std::path::Path::new(&agent_plist_file).exists(),
            std::path::Path::new(&daemon_plist_path()).exists(),
        ) && !crate::service_signer::agent_refuses_this_build();
    }

    let Some(install_script) = PRIVILEGES_SCRIPTS_DIR.get_file("install.scpt") else {
        return false;
    };
    let Some(install_script_body) = install_script
        .contents_utf8()
        .map(|body| correct_app_name("install.scpt", body)) else {
        return false;
    };

    let Some(agent_plist) = PRIVILEGES_SCRIPTS_DIR.get_file("agent.plist") else {
        return false;
    };
    let Some(agent_plist_body) = agent_plist
        .contents_utf8()
        .map(|body| correct_app_name("agent.plist", body)) else {
        return false;
    };

    std::thread::spawn(move || {
        match std::process::Command::new("osascript")
            .arg("-e")
            .arg(install_script_body)
            .arg(agent_plist_body)
            .status()
        {
            Err(e) => {
                log::error!("run osascript failed: {}", e);
            }
            _ => {
                let installed = std::path::Path::new(&agent_plist_file).exists();
                log::info!("Agent file {} installed: {}", agent_plist_file, installed);
                if installed {
                    log::info!("launch server");
                    std::process::Command::new("launchctl")
                        .args(&["load", "-w", &agent_plist_file])
                        .status()
                        .ok();
                }
            }
        }
    });
    false
}

fn correct_app_name(file: &str, s: &str) -> String {
    if let Some(branded) = hbb_common::brand::script_file(file, s) {
        return branded;
    }
    let s = s.replace("hoptodesk", &crate::get_app_name_lower());
    let s = s.replace("HopToDesk", &crate::get_app_name().replace(' ', ""));
    s
}

pub fn uninstall_service(show_new_window: bool, sync: bool) -> bool {
    // to-do: do together with win/linux about refactory start/stop service
    if !std::path::Path::new(&agent_plist_path()).exists() {
        return false;
    }

    let Some(script_file) = PRIVILEGES_SCRIPTS_DIR.get_file("uninstall.scpt") else {
        return false;
    };
    let Some(script_body) = script_file
        .contents_utf8()
        .map(|body| correct_app_name("uninstall.scpt", body)) else {
        return false;
    };

    let func = move || {
        match std::process::Command::new("osascript")
            .arg("-e")
            .arg(script_body)
            .status()
        {
            Err(e) => {
                log::error!("run osascript failed: {}", e);
            }
            _ => {
                let agent_plist_file = agent_plist_path();
                let uninstalled = !std::path::Path::new(&agent_plist_file).exists();
                log::info!(
                    "Agent file {} uninstalled: {}",
                    agent_plist_file,
                    uninstalled
                );
                if uninstalled {
                    if !show_new_window {
                        let _ = crate::ipc::close_all_instances();
                        // leave ipc a little time
                        std::thread::sleep(std::time::Duration::from_millis(300));
                    }
                    crate::ipc::set_option("stop-service", "Y");
                    std::process::Command::new("launchctl")
                        .args(&["remove", &format!("{}_server", service_label())])
                        .status()
                        .ok();
                    if show_new_window {
                        std::process::Command::new("open")
                            .arg("-n")
                            .arg(&format!("/Applications/{}.app", crate::get_app_name()))
                            .spawn()
                            .ok();
                        // leave open a little time
                        std::thread::sleep(std::time::Duration::from_millis(300));
                    }
                    quit_gui();
                }
            }
        }
    };
    if sync {
        func();
    } else {
        std::thread::spawn(func);
    }
    true
}

pub fn get_cursor_pos() -> Option<(i32, i32)> {
    unsafe {
        let e = CGEventCreate(0 as _);
        let point = CGEventGetLocation(e);
        CFRelease(e);
        Some((point.x as _, point.y as _))
    }
}

pub fn get_focused_display(displays: Vec<DisplayInfo>) -> Option<usize> {
    autoreleasepool(|| unsafe_get_focused_display(displays))
}

fn unsafe_get_focused_display(displays: Vec<DisplayInfo>) -> Option<usize> {
    unsafe {
        let main_screen: id = msg_send![class!(NSScreen), mainScreen];
        let screen: id = msg_send![main_screen, deviceDescription];
        let id: id =
            msg_send![screen, objectForKey: NSString::alloc(nil).init_str("NSScreenNumber")];
        let display_name: u32 = msg_send![id, unsignedIntValue];

        displays
            .iter()
            .position(|d| d.name == display_name.to_string())
    }
}


pub fn get_cursor() -> ResultType<Option<u64>> {
    autoreleasepool(|| unsafe_get_cursor())
}

fn unsafe_get_cursor() -> ResultType<Option<u64>> {
	    unsafe {
        let seed = CGSCurrentCursorSeed();
        if seed == LATEST_SEED {
            return Ok(None);
        }
        LATEST_SEED = seed;
    }
    let c = get_cursor_id()?;
    Ok(Some(c.1))
}

pub fn reset_input_cache() {
    unsafe {
        LATEST_SEED = 0;
    }
}

fn get_cursor_id() -> ResultType<(id, u64)> {
    unsafe {
        let c: id = msg_send![class!(NSCursor), currentSystemCursor];
        if c == nil {
            bail!("Failed to call [NSCursor currentSystemCursor]");
        }
        let hotspot: NSPoint = msg_send![c, hotSpot];
        let img: id = msg_send![c, image];
        if img == nil {
            bail!("Failed to call [NSCursor image]");
        }
        let size: NSSize = msg_send![img, size];
        let tif: id = msg_send![img, TIFFRepresentation];
        if tif == nil {
            bail!("Failed to call [NSImage TIFFRepresentation]");
        }
        let rep: id = msg_send![class!(NSBitmapImageRep), imageRepWithData: tif];
        if rep == nil {
            bail!("Failed to call [NSBitmapImageRep imageRepWithData]");
        }
        let rep_size: NSSize = msg_send![rep, size];
        let mut hcursor =
            size.width + size.height + hotspot.x + hotspot.y + rep_size.width + rep_size.height;
        let x = (rep_size.width * hotspot.x / size.width) as usize;
        let y = (rep_size.height * hotspot.y / size.height) as usize;
        for i in 0..2 {
            let mut x2 = x + i;
            if x2 >= rep_size.width as usize {
                x2 = rep_size.width as usize - 1;
            }
            let mut y2 = y + i;
            if y2 >= rep_size.height as usize {
                y2 = rep_size.height as usize - 1;
            }
            let color: id = msg_send![rep, colorAtX:x2 y:y2];
            if color != nil {
                let r: f64 = msg_send![color, redComponent];
                let g: f64 = msg_send![color, greenComponent];
                let b: f64 = msg_send![color, blueComponent];
                let a: f64 = msg_send![color, alphaComponent];
                hcursor += (r + g + b + a) * (255 << i) as f64;
            }
        }
        Ok((c, hcursor as _))
    }
}

pub fn get_cursor_data(hcursor: u64) -> ResultType<CursorData> {
    autoreleasepool(|| unsafe_get_cursor_data(hcursor))
}

// https://github.com/stweil/OSXvnc/blob/master/OSXvnc-server/mousecursor.c
fn unsafe_get_cursor_data(hcursor: u64) -> ResultType<CursorData> {
    unsafe {
        let (c, hcursor2) = get_cursor_id()?;
        if hcursor != hcursor2 {
            bail!("cursor changed");
        }
        let hotspot: NSPoint = msg_send![c, hotSpot];
        let img: id = msg_send![c, image];
        let size: NSSize = msg_send![img, size];
        let reps: id = msg_send![img, representations];
        if reps == nil {
            bail!("Failed to call [NSImage representations]");
        }
        let nreps: usize = msg_send![reps, count];
        if nreps == 0 {
            bail!("Get empty [NSImage representations]");
        }
        let rep: id = msg_send![reps, objectAtIndex: 0];
        let mut colors: Vec<u8> = Vec::new();
        colors.reserve((size.height * size.width) as usize * 4);
        // TIFF is rgb colorspace, no need to convert
        // let cs: id = msg_send![class!(NSColorSpace), sRGBColorSpace];
        for y in 0..(size.height as _) {
            for x in 0..(size.width as _) {
                let color: id = msg_send![rep, colorAtX:x as cocoa::foundation::NSInteger y:y as cocoa::foundation::NSInteger];
                if color == nil {
                    continue;
                }
                let r: f64 = msg_send![color, redComponent];
                let g: f64 = msg_send![color, greenComponent];
                let b: f64 = msg_send![color, blueComponent];
                let a: f64 = msg_send![color, alphaComponent];
                colors.push((r * 255.) as _);
                colors.push((g * 255.) as _);
                colors.push((b * 255.) as _);
                colors.push((a * 255.) as _);
            }
        }
        Ok(CursorData {
            id: hcursor,
            colors: colors.into(),
            hotx: hotspot.x as _,
            hoty: hotspot.y as _,
            width: size.width as _,
            height: size.height as _,
            ..Default::default()
        })
    }
}

fn get_active_user(t: &str) -> String {
    if let Ok(output) = std::process::Command::new("ls")
        .args(vec![t, "/dev/console"])
        .output()
    {
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            if let Some(n) = line.split_whitespace().nth(2) {
                return n.to_owned();
            }
        }
    }
    "".to_owned()
}

pub fn is_logon_screen() -> bool {
    is_prelogin() || is_locked()
}

pub fn get_active_username() -> String {
    get_active_user("-l")
}

pub fn get_active_userid() -> String {
    get_active_user("-n")
}

pub fn get_active_user_home() -> Option<PathBuf> {
    let username = get_active_username();
    if !username.is_empty() {
        let home = PathBuf::from(format!("/Users/{}", username));
        if home.exists() {
            return Some(home);
        }
    }
    None
}

pub fn is_prelogin() -> bool {
    get_active_userid() == "0"
}

// https://stackoverflow.com/questions/11505255/osx-check-if-the-screen-is-locked
// No "CGSSessionScreenIsLocked" can be found when macOS is not locked.
//
// `ioreg -n Root -d1` returns `"CGSSessionScreenIsLocked"=Yes`
// `ioreg -n Root -d1 -a` returns
// ```
// ...
//    <key>CGSSessionScreenIsLocked</key>
//    <true/>
// ...
// ```
pub fn is_locked() -> bool {
    match std::process::Command::new("ioreg")
        .arg("-n")
        .arg("Root")
        .arg("-d1")
        .output()
    {
        Ok(output) => {
            let output_str = String::from_utf8_lossy(&output.stdout);
            // Although `"CGSSessionScreenIsLocked"=Yes` was printed on my macOS,
            // I also check `"CGSSessionScreenIsLocked"=true` for better compability.
            output_str.contains("\"CGSSessionScreenIsLocked\"=Yes")
                || output_str.contains("\"CGSSessionScreenIsLocked\"=true")
        }
        Err(e) => {
            log::error!("Failed to query ioreg for the lock state: {}", e);
            false
        }
    }
}

pub fn is_root() -> bool {
    crate::username() == "root"
}

pub fn run_as_user(arg: Vec<&str>) -> ResultType<Option<std::process::Child>> {
    let uid = get_active_userid();
    let cmd = std::env::current_exe()?;
    let mut args = vec!["asuser", &uid, cmd.to_str().unwrap_or("")];
    args.append(&mut arg.clone());
    let task = std::process::Command::new("launchctl").args(args).spawn()?;
    Ok(Some(task))
}

pub fn lock_screen() {
    std::process::Command::new(
        "/System/Library/CoreServices/Menu Extras/User.menu/Contents/Resources/CGSession",
    )
    .arg("-suspend")
    .output()
    .ok();
}

pub fn start_os_service() {
    log::info!("Username: {}", crate::username());
    if let Err(err) = crate::ipc::start("_service") {
        log::error!("Failed to start ipc_service: {}", err);
    }

}

pub fn block_input(v: bool) -> (bool, String) {
    (unsafe { MacSetBlockInput(v) }, "".to_owned())
}

pub fn is_installed() -> bool {
    if let Ok(p) = std::env::current_exe() {
        return p
            .to_str()
            .unwrap_or_default()
            .starts_with(&format!("/Applications/{}.app", crate::get_app_name()));
    }
    false
}

pub fn quit_gui() {
    if unsafe { hbb_common::libc::pthread_main_np() } != 0 {
        unsafe { hide_and_terminate() };
        return;
    }
    dispatch::Queue::main().exec_async(|| unsafe { hide_and_terminate() });
    std::thread::spawn(|| {
        std::thread::sleep(std::time::Duration::from_secs(3));
        log::warn!("Quit: the main thread did not end the app within 3 s, exiting");
        std::process::exit(0);
    });
}

unsafe fn hide_and_terminate() {
    let app = cocoa::appkit::NSApp();
    let () = msg_send![app, hide: nil];
    std::thread::sleep(std::time::Duration::from_millis(50));
    let () = msg_send![app, terminate: nil];
}

pub fn get_double_click_time() -> u32 {
    // to-do: https://github.com/servo/core-foundation-rs/blob/786895643140fa0ee4f913d7b4aeb0c4626b2085/cocoa/src/appkit.rs#L2823
    500 as _
}

pub fn hide_dock() {
    unsafe {
        NSApp().setActivationPolicy_(NSApplicationActivationPolicyAccessory);
    }
}

pub fn disable_app_nap() {
    unsafe {
        let process_info: id = msg_send![class!(NSProcessInfo), processInfo];
        let reason = NSString::alloc(nil).init_str(&hbb_common::brand::text("HopToDesk session active"));
        let activity: id =
            msg_send![process_info, beginActivityWithOptions: 0x00EFFFFFu64 reason: reason];
        let _: id = msg_send![activity, retain];
    }
}

pub fn set_cm_window_over_fullscreen(view: *mut c_void) {
    if view.is_null() {
        return;
    }
    unsafe {
        let view: id = view as id;
        let window: id = msg_send![view, window];
        if window == nil {
            return;
        }
        let can_join_all_spaces: NSUInteger = 1 << 0;
        let full_screen_auxiliary: NSUInteger = 1 << 8;
        let current: NSUInteger = msg_send![window, collectionBehavior];
        let _: () =
            msg_send![window, setCollectionBehavior: current | can_join_all_spaces | full_screen_auxiliary];
        log::info!("[CM] over-fullscreen window behavior + accessory/no-activate applied");
    }
}

#[inline]
fn get_server_start_time_of(p: &Process, path: &PathBuf) -> Option<i64> {
    let cmd = p.cmd();
    if cmd.len() <= 1 {
        return None;
    }
    if &cmd[1] != "--server" {
        return None;
    }
    let Ok(cur) = std::fs::canonicalize(p.exe()) else {
        return None;
    };
    if &cur != path {
        return None;
    }
    Some(p.start_time() as _)
}

#[inline]
#[allow(dead_code)]
fn get_server_start_time(sys: &mut System, path: &PathBuf) -> Option<(i64, Pid)> {
    sys.refresh_processes_specifics(ProcessRefreshKind::new());
    for (_, p) in sys.processes() {
        if let Some(t) = get_server_start_time_of(p, path) {
            return Some((t, p.pid() as _));
        }
    }
    None
}

pub fn handle_application_should_open_untitled_file() {
    hbb_common::log::debug!("icon clicked on finder");
    let x = std::env::args().nth(1).unwrap_or_default();
    if x == "--server" || x == "--cm" || x == "--tray" {
        std::thread::spawn(move || crate::handle_url_scheme("".to_lowercase()));
    }
}

pub fn resolutions(name: &str) -> Vec<Resolution> {
    let mut v = vec![];
    if let Ok(display) = name.parse::<u32>() {
        let mut num = 0;
        unsafe {
            if YES == MacGetModeNum(display, &mut num) {
                let (mut widths, mut heights, mut _hidpis) =
                    (vec![0; num as _], vec![0; num as _], vec![NO; num as _]);
                let mut real_num = 0;
                if YES
                    == MacGetModes(
                        display,
                        widths.as_mut_ptr(),
                        heights.as_mut_ptr(),
                        _hidpis.as_mut_ptr(),
                        num,
                        &mut real_num,
                    )
                {
                    if real_num <= num {
                        v = (0..real_num)
                            .map(|i| Resolution {
                                width: widths[i as usize] as _,
                                height: heights[i as usize] as _,
                                ..Default::default()
                            })
                            .collect::<Vec<_>>();
                        // Sort by (w, h), desc
                        v.sort_by(|a, b| {
                            if a.width == b.width {
                                b.height.cmp(&a.height)
                            } else {
                                b.width.cmp(&a.width)
                            }
                        });
                        // Remove duplicates
                        v.dedup_by(|a, b| a.width == b.width && a.height == b.height);
                        // Filter out the ones that are less than width 800 (800x600) if there are too many.
                        // We can also do this filtering on the client side, but it is better not to change the client side to reduce the impact.
                        if v.len() > 15 {
                            // Most width > 800, so it's ok to remove the small ones.
                            v.retain(|r| r.width >= 800);
                        }
                        if v.len() > 15 {
                            // Ignore if the length is still too long.
                        }
                    }
                }
            }
        }
    }
    v
}

pub fn current_resolution(name: &str) -> ResultType<Resolution> {
    let display = name.parse::<u32>().map_err(|e| anyhow!(e))?;
    unsafe {
        let (mut width, mut height) = (0, 0);
        if NO == MacGetMode(display, &mut width, &mut height) {
            bail!("MacGetMode failed");
        }
        Ok(Resolution {
            width: width as _,
            height: height as _,
            ..Default::default()
        })
    }
}

pub fn change_resolution_directly(name: &str, width: usize, height: usize) -> ResultType<()> {
    let display = name.parse::<u32>().map_err(|e| anyhow!(e))?;
    unsafe {
        if NO == MacSetMode(display, width as _, height as _, true) {
            bail!("MacSetMode failed");
        }
    }
    Ok(())
}

pub fn check_super_user_permission() -> ResultType<bool> {
    unsafe { Ok(MacCheckAdminAuthorization() == YES) }
}

pub fn elevate(args: Vec<&str>, prompt: &str) -> ResultType<bool> {
    let cmd = std::env::current_exe()?;
    match cmd.to_str() {
        Some(cmd) => {
            let mut cmd_with_args = cmd.to_string();
            for arg in args {
                cmd_with_args = format!("{} {}", cmd_with_args, arg);
            }
            let script = format!(
                r#"do shell script "{}" with prompt "{}" with administrator privileges"#,
                cmd_with_args, prompt
            );
            match std::process::Command::new("osascript")
                .arg("-e")
                .arg(script)
                .arg(&get_active_username())
                .status()
            {
                Err(e) => {
                    bail!("Failed to run osascript: {}", e);
                }
                Ok(status) => Ok(status.success() && status.code() == Some(0)),
            }
        }
        None => {
            bail!("Failed to get current exe str");
        }
    }
}

pub struct WakeLock(Option<keepawake::AwakeHandle>);

impl WakeLock {
    pub fn new(display: bool, idle: bool, sleep: bool) -> Self {
        let handle = keepawake::Builder::new()
            .display(display)
            .idle(idle)
            .sleep(sleep)
            .reason(format!("{} remote session", crate::get_app_name()))
            .create();
        if let Err(e) = &handle {
            log::error!("Failed to create wakelock: {e:?}");
        }
        WakeLock(handle.ok())
    }

    pub fn set_display(&mut self, display: bool) -> ResultType<()> {
        if let Some(handle) = self.0.as_mut() {
            handle
                .set_display(display)
                .map_err(|e| anyhow!("{e}"))?;
        }
        Ok(())
    }
}

// ── Remote Printing (macOS via CUPS) ──

pub fn virtual_printer_name() -> String {
    format!("{}-Printer", crate::get_app_name().replace(' ', ""))
}

pub fn cups_backend_path() -> String {
    format!("/usr/libexec/cups/backend/{}", crate::get_app_name_lower())
}

const SENDS_TO_ROOT_OR_CONSOLE_OWNER: &str = r#"if [ -n "$SOCKET_OWNER" ] && [ -n "$CONSOLE_OWNER" ] && [ "$SOCKET_OWNER" != "0" ] && [ "$SOCKET_OWNER" != "$CONSOLE_OWNER" ]; then"#;
const SENDS_TO_ROOT_ONLY: &str = r#"if [ "$SOCKET_OWNER" != "0" ]; then"#;

fn shared_cups_backend_script() -> String {
    cups_backend_script().replace(SENDS_TO_ROOT_OR_CONSOLE_OWNER, SENDS_TO_ROOT_ONLY)
}

fn cups_backend_script() -> String {
    let scheme = crate::get_app_name_lower();
    hbb_common::brand::text(&format!(
        r#"#!/bin/sh
# HopToDesk virtual printer backend — pipes print data to Unix socket
if [ $# -eq 0 ]; then
    echo "direct {scheme} \"Unknown\" \"HopToDesk Printer\""
    exit 0
fi
SOCKET_OWNER=$(/usr/bin/stat -f %u /tmp/hoptodesk-printer.sock 2>/dev/null)
CONSOLE_OWNER=$(/usr/bin/stat -f %u /dev/console 2>/dev/null)
if [ -n "$SOCKET_OWNER" ] && [ -n "$CONSOLE_OWNER" ] && [ "$SOCKET_OWNER" != "0" ] && [ "$SOCKET_OWNER" != "$CONSOLE_OWNER" ]; then
    exit 0
fi
# CUPS passes filename as $6 if available, otherwise data is on stdin
if [ -n "$6" ]; then
    cat "$6" | /usr/bin/nc -U /tmp/hoptodesk-printer.sock
else
    cat | /usr/bin/nc -U /tmp/hoptodesk-printer.sock
fi
exit 0
"#
    ))
    .into_owned()
}

const CUPS_PPD_CONTENT: &str = r#"*PPD-Adobe: "4.3"
*FormatVersion: "4.3"
*FileVersion: "1.0"
*LanguageVersion: English
*Manufacturer: "HopToDesk"
*ModelName: "HopToDesk Printer"
*ShortNickName: "HopToDesk Printer"
*NickName: "HopToDesk Printer"
*PCFileName: "hoptodesk.ppd"
*Product: "(HopToDesk Printer)"
*cupsFilter: "application/pdf 0 -"
*ColorDevice: True
*DefaultColorSpace: RGB
*FileSystem: False
*Throughput: "1"
*LandscapeOrientation: Plus90
*TTRasterizer: Type42
*OpenUI *PageSize/Page Size: PickOne
*DefaultPageSize: Letter
*PageSize Letter/US Letter: "<</PageSize[612 792]/ImagingBBox null>>setpagedevice"
*PageSize A4/A4: "<</PageSize[595 842]/ImagingBBox null>>setpagedevice"
*CloseUI: *PageSize
*OpenUI *PageRegion: PickOne
*DefaultPageRegion: Letter
*PageRegion Letter/US Letter: "<</PageSize[612 792]/ImagingBBox null>>setpagedevice"
*PageRegion A4/A4: "<</PageSize[595 842]/ImagingBBox null>>setpagedevice"
*CloseUI: *PageRegion
*DefaultImageableArea: Letter
*ImageableArea Letter/US Letter: "0 0 612 792"
*ImageableArea A4/A4: "0 0 595 842"
*DefaultPaperDimension: Letter
*PaperDimension Letter/US Letter: "612 792"
*PaperDimension A4/A4: "595 842"
"#;

/// List available printers via `lpstat -a`
pub fn get_printers() -> Vec<String> {
    let output = match std::process::Command::new("lpstat").arg("-a").output() {
        Ok(o) => o,
        Err(e) => {
            log::warn!("lpstat failed: {}", e);
            return Vec::new();
        }
    };
    let stdout = String::from_utf8_lossy(&output.stdout);
    let own = virtual_printer_name();
    stdout
        .lines()
        .filter_map(|line| {
            // Format: "PrinterName accepting requests since ..."
            let name = line.split_whitespace().next()?;
            if name == own {
                None // hide our virtual printer
            } else {
                Some(name.to_string())
            }
        })
        .collect()
}

/// Get the default printer via `lpstat -d`
pub fn get_default_printer() -> Option<String> {
    let output = std::process::Command::new("lpstat").arg("-d").output().ok()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    // Format: "system default destination: PrinterName"
    stdout.trim().rsplit(": ").next().map(|s| s.to_string())
}

/// Send print data (PDF) to a local printer
pub fn send_raw_data_to_printer(printer: Option<String>, data: Vec<u8>) -> ResultType<Option<String>> {
    let tmp_path = hbb_common::fs::write_private_temp_file(&hbb_common::brand::text("HopToDesk_Print"), "pdf", &data)?;

    let mut cmd = std::process::Command::new("lp");
    if let Some(ref name) = printer {
        cmd.arg("-d").arg(name);
    }
    cmd.arg(&tmp_path);

    let status = cmd.status()?;
    let _ = std::fs::remove_file(&tmp_path);
    if status.success() {
        log::info!("Print job sent successfully");
        Ok(None)
    } else {
        bail!("lp command failed with status {}", status)
    }
}

/// Check if our virtual printer is installed
pub fn is_virtual_printer_installed() -> bool {
    std::process::Command::new("lpstat")
        .arg("-p")
        .arg(virtual_printer_name())
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Install the CUPS virtual printer backend + printer.
/// Skips if already installed with current backend. One-time admin prompt.
pub fn install_virtual_printer() -> ResultType<()> {
    if is_virtual_printer_installed() {
        // Check if backend script is current — if not, we need to update
        let needs_update = std::fs::read_to_string(cups_backend_path())
            .map(|content| content != cups_backend_script())
            .unwrap_or(true);
        if !needs_update {
            log::info!("Virtual printer already installed and up to date");
            return Ok(());
        }
        log::info!("Virtual printer installed but backend outdated, updating...");
    }

    // Write backend script and PPD to temp files
    let tmp_script = hbb_common::fs::write_private_temp_file(
        "hoptodesk-cups-backend",
        "sh",
        cups_backend_script().as_bytes(),
    )?;
    let tmp_ppd = hbb_common::fs::write_private_temp_file(
        "hoptodesk-cups",
        "ppd",
        hbb_common::brand::text(CUPS_PPD_CONTENT).as_bytes(),
    )?;

    let install_cmd = format!(
        r#"do shell script "cp '{tmp_script}' {backend} && chmod 700 {backend} && /usr/sbin/lpadmin -p {printer} -v {uri} -E -P '{tmp_ppd}' -o printer-is-shared=false" with administrator privileges"#,
        tmp_script = tmp_script.display(),
        backend = cups_backend_path(),
        tmp_ppd = tmp_ppd.display(),
        printer = virtual_printer_name(),
        uri = crate::get_uri_prefix(),
    );

    let status = std::process::Command::new("osascript")
        .arg("-e")
        .arg(&install_cmd)
        .status()?;

    let _ = std::fs::remove_file(&tmp_script);
    let _ = std::fs::remove_file(&tmp_ppd);

    if status.success() {
        log::info!("Virtual printer installed successfully");
        Ok(())
    } else {
        bail!("Failed to install virtual printer (osascript exit {})", status)
    }
}

/// Uninstall the CUPS virtual printer
pub fn uninstall_virtual_printer() -> ResultType<()> {
    if !is_virtual_printer_installed() {
        return Ok(());
    }

    let cmd = format!(
        r#"do shell script "/usr/sbin/lpadmin -x {} && rm -f {}" with administrator privileges"#,
        virtual_printer_name(), cups_backend_path(),
    );

    let status = std::process::Command::new("osascript")
        .arg("-e")
        .arg(&cmd)
        .status()?;

    if status.success() {
        log::info!("Virtual printer uninstalled");
        Ok(())
    } else {
        bail!("Failed to uninstall virtual printer")
    }
}

pub fn install_virtual_printer_as_root() -> ResultType<()> {
    let backend = cups_backend_path();
    let script = shared_cups_backend_script();
    if is_virtual_printer_installed() && std::fs::read_to_string(&backend).map_or(false, |content| content == script) {
        return Ok(());
    }
    {
        use std::os::unix::fs::OpenOptionsExt;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o700)
            .custom_flags(hbb_common::libc::O_NOFOLLOW)
            .open(&backend)?;
        std::io::Write::write_all(&mut file, script.as_bytes())?;
    }
    std::fs::set_permissions(&backend, std::os::unix::fs::PermissionsExt::from_mode(0o700))?;
    let ppd = hbb_common::fs::write_private_temp_file(
        "hoptodesk-cups",
        "ppd",
        hbb_common::brand::text(CUPS_PPD_CONTENT).as_bytes(),
    )?;
    let status = std::process::Command::new("/usr/sbin/lpadmin")
        .args(["-p", &virtual_printer_name(), "-v", &crate::get_uri_prefix(), "-E", "-P"])
        .arg(&ppd)
        .args(["-o", "printer-is-shared=false"])
        .status();
    let _ = std::fs::remove_file(&ppd);
    if status?.success() {
        log::info!("The shared host installed the virtual printer");
        Ok(())
    } else {
        bail!("The shared host could not add the virtual printer")
    }
}

pub fn remove_shared_printer() {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    let shared = std::fs::read_to_string(cups_backend_path()).map_or(false, |content| content.contains(SENDS_TO_ROOT_ONLY));
    if shared {
        if let Err(e) = uninstall_virtual_printer_as_root() {
            log::warn!("{}", e);
        }
    }
    let socket = super::print_socket::PRINTER_SOCKET_PATH;
    let roots = std::fs::symlink_metadata(socket).map_or(false, |meta| meta.file_type().is_socket() && meta.uid() == 0);
    if roots {
        let _ = std::fs::remove_file(socket);
    }
}

pub fn uninstall_virtual_printer_as_root() -> ResultType<()> {
    if !is_virtual_printer_installed() {
        return Ok(());
    }
    let status = std::process::Command::new("/usr/sbin/lpadmin")
        .args(["-x", &virtual_printer_name()])
        .status()?;
    let _ = std::fs::remove_file(cups_backend_path());
    if status.success() {
        log::info!("The shared host removed the virtual printer");
        Ok(())
    } else {
        bail!("The shared host could not remove the virtual printer")
    }
}

fn user_settings_dirs() -> Vec<PathBuf> {
    let app_name = hbb_common::config::APP_NAME.read().unwrap().clone();
    let org = hbb_common::config::ORG.read().unwrap().clone();
    let sub = format!("Library/Preferences/{}.{}", org, app_name);
    std::fs::read_dir("/Users")
        .map(|entries| entries.flatten().map(|entry| entry.path().join(&sub)).collect())
        .unwrap_or_default()
}

pub fn give_settings_back_to_users() {
    if !super::runs_as_root() {
        return;
    }
    for dir in user_settings_dirs() {
        crate::settings_give_back::give_back(&dir, None);
    }
}

const LONGEST_GIVE_BACK_BEFORE_A_HOST_RESTART: std::time::Duration = std::time::Duration::from_secs(10);

fn console_user_home() -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let console_user = crate::shared_mac::console_uid()?;
    if console_user == 0 {
        return None;
    }
    let entry = unsafe { hbb_common::libc::getpwuid(console_user) };
    if entry.is_null() || unsafe { (*entry).pw_dir.is_null() } {
        return None;
    }
    let home = unsafe { std::ffi::CStr::from_ptr((*entry).pw_dir) };
    Some(PathBuf::from(std::ffi::OsStr::from_bytes(home.to_bytes())))
}

fn console_user_first(mut dirs: Vec<PathBuf>, console_home: Option<&std::path::Path>) -> Vec<PathBuf> {
    if let Some(home) = console_home.filter(|home| home.is_absolute()) {
        dirs.sort_by_key(|dir| !dir.starts_with(home));
    }
    dirs
}

#[derive(Default)]
struct GiveBackCount {
    folders: usize,
    given_back: usize,
    refused: usize,
    stopped_early: bool,
}

impl GiveBackCount {
    fn add(&mut self, outcome: crate::settings_give_back::Outcome) {
        use crate::settings_give_back::Outcome;
        self.folders += 1;
        match outcome {
            Outcome::GaveBack => self.given_back += 1,
            Outcome::Refused => self.refused += 1,
            Outcome::NothingToGiveBack => {}
        }
    }

    fn summary(&self) -> String {
        let counts = format!(
            "{} settings give-back: checked {} entries of /Users, given back {}, refused {}",
            hbb_common::config::APP_NAME.read().unwrap(),
            self.folders,
            self.given_back,
            self.refused
        );
        if self.stopped_early {
            format!(
                "{}, stopped after {} seconds because a home folder did not answer",
                counts,
                LONGEST_GIVE_BACK_BEFORE_A_HOST_RESTART.as_secs()
            )
        } else {
            counts
        }
    }
}

pub fn give_settings_back_before_a_host_restart() {
    use std::io::Write;
    if !super::runs_as_root() {
        return;
    }
    hbb_common::init_log(false, "give-settings-back");
    let (outcomes, received) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for dir in console_user_first(user_settings_dirs(), console_user_home().as_deref()) {
            if outcomes.send(crate::settings_give_back::give_back(&dir, None)).is_err() {
                break;
            }
        }
    });
    let deadline = std::time::Instant::now() + LONGEST_GIVE_BACK_BEFORE_A_HOST_RESTART;
    let mut count = GiveBackCount::default();
    loop {
        match received.recv_timeout(deadline.saturating_duration_since(std::time::Instant::now())) {
            Ok(outcome) => count.add(outcome),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                count.stopped_early = true;
                break;
            }
        }
    }
    let summary = count.summary();
    if count.stopped_early {
        log::warn!("{}", summary);
    } else {
        log::info!("{}", summary);
    }
    writeln!(std::io::stdout(), "{}", summary).ok();
}

pub fn prelogin_owner_config_dirs() -> Vec<PathBuf> {
    let app_name = hbb_common::config::APP_NAME.read().unwrap().clone();
    let mut found = Vec::new();
    for dir in user_settings_dirs() {
        if let Ok(meta) = std::fs::metadata(dir.join(format!("{}.toml", app_name))) {
            if let Ok(modified) = meta.modified() {
                found.push((modified, dir));
            }
        }
    }
    found.sort_by(|a, b| b.0.cmp(&a.0));
    found.into_iter().map(|(_, dir)| dir).collect()
}

struct PreloginCandidate {
    dir: PathBuf,
    id: String,
    linked: bool,
}

fn pick_prelogin_identity(newest_first: Vec<PreloginCandidate>, enrolled: Option<&str>) -> Option<PathBuf> {
    if let Some(enrolled) = enrolled {
        return newest_first.into_iter().find(|candidate| candidate.id == enrolled).map(|candidate| candidate.dir);
    }
    let mut linked_ids: Vec<&str> = Vec::new();
    for candidate in newest_first.iter().filter(|candidate| candidate.linked) {
        if !linked_ids.contains(&candidate.id.as_str()) {
            linked_ids.push(&candidate.id);
        }
    }
    if linked_ids.len() > 1 {
        log::warn!(
            "Several dashboard-linked IDs on this Mac ({}), the login window uses the newest: {}",
            linked_ids.join(", "),
            linked_ids[0]
        );
    }
    let first_linked = newest_first.iter().position(|candidate| candidate.linked).unwrap_or(0);
    newest_first.into_iter().nth(first_linked).map(|candidate| candidate.dir)
}

pub fn prelogin_identity_dir() -> Option<PathBuf> {
    let enrolled = crate::device_link::pinned().map(|link| link.device_id).filter(|id| !id.is_empty());
    let candidates = prelogin_owner_config_dirs()
        .into_iter()
        .filter_map(|dir| {
            let id = Config::load_from_dir(&dir)?.id.clone();
            let linked = Config2::load_from_dir(&dir).map_or(false, |config2| {
                config2.options.get("dashboard_user_id").map_or(false, |account| !account.is_empty())
            });
            Some(PreloginCandidate { dir, id, linked })
        })
        .collect();
    pick_prelogin_identity(candidates, enrolled.as_deref())
}

pub fn mirror_identity_from(dir: &std::path::Path) -> bool {
    let Some(config) = Config::load_from_dir(dir) else {
        return false;
    };
    Config::set(config);
    if let Some(mut config2) = Config2::load_from_dir(dir) {
        crate::device_link::keep_root_values(&mut config2.options, &Config2::get().options);
        Config2::set(config2);
    }
    for name in ["LastToken.toml", "TeamID.toml"] {
        let src = dir.join(name);
        if src.is_file() {
            std::fs::copy(&src, Config::path(name)).ok();
        }
    }
    log::info!("prelogin identity mirrored from {}", dir.display());
    true
}

pub fn restart_login_window_host() {
    let target = format!("loginwindow/{}", agent_label());
    if launchctl(&["print", &target]) {
        let restarted = launchctl(&["kickstart", "-k", &target]);
        log::info!("Login window host restart requested: {}", restarted);
    }
}

#[tokio::main(flavor = "current_thread")]
pub async fn sync_prelogin_identity() -> bool {
    if crate::ipc::connect(300, "").await.is_ok() {
        return false;
    }
    match prelogin_identity_dir() {
        Some(dir) => {
            mirror_identity_from(&dir);
        }
        None if crate::device_link::pinned().is_some() => {
            log::info!("No user holds the enrolled ID, the login window keeps its own identity");
        }
        None => {}
    }
    unsafe {
        if PostEventAuthStatus() != YES {
            log::warn!("post event access denied, input will not work before login");
        }
    }
    true
}

pub async fn reboot() -> ResultType<()> {
    system_shutdown::reboot().map_err(|err| anyhow!("{}", err))
}

#[cfg(test)]
mod swap_exhaustion_tests {
    use super::*;

    const PROC_SETPC_SUSPEND: i32 = 2;

    #[test]
    fn a_process_macos_would_pause_is_kept_running() {
        assert_eq!(unsafe { proc_setpcontrol(PROC_SETPC_SUSPEND) }, 0);
        assert_eq!(swap_exhaustion_action(), Some(PROC_FLAG_PC_SUSP));
        keep_running_when_swap_runs_out();
        assert_eq!(swap_exhaustion_action(), Some(0));
    }
}

#[cfg(test)]
mod prelogin_identity_tests {
    use super::*;

    fn candidate(name: &str, id: &str, linked: bool) -> PreloginCandidate {
        PreloginCandidate { dir: PathBuf::from(format!("/Users/{}/Library/Preferences/app", name)), id: id.to_owned(), linked }
    }

    fn dir(name: &str) -> Option<PathBuf> {
        Some(PathBuf::from(format!("/Users/{}/Library/Preferences/app", name)))
    }

    #[test]
    fn a_linked_user_wins_over_a_newer_unlinked_one() {
        let found = vec![candidate("example2", "100000002", false), candidate("example", "100000001", true)];
        assert_eq!(pick_prelogin_identity(found, None), dir("example"));
    }

    #[test]
    fn without_a_linked_user_the_newest_wins() {
        let found = vec![candidate("example2", "100000002", false), candidate("example", "100000001", false)];
        assert_eq!(pick_prelogin_identity(found, None), dir("example2"));
        assert_eq!(pick_prelogin_identity(Vec::new(), None), None);
    }

    #[test]
    fn among_linked_users_the_newest_wins() {
        let found = vec![
            candidate("example3", "100000003", false),
            candidate("example2", "100000002", true),
            candidate("example", "100000001", true),
        ];
        assert_eq!(pick_prelogin_identity(found, None), dir("example2"));
    }

    #[test]
    fn an_enrolled_id_still_decides() {
        let found = vec![candidate("example2", "100000002", true), candidate("example", "100000001", false)];
        assert_eq!(pick_prelogin_identity(found, Some("100000001")), dir("example"));
        let found = vec![candidate("example2", "100000002", true)];
        assert_eq!(pick_prelogin_identity(found, Some("100000009")), None);
    }
}

#[cfg(test)]
mod give_back_order_tests {
    use super::*;
    use std::path::Path;

    fn dirs(names: &[&str]) -> Vec<PathBuf> {
        names.iter().map(|name| PathBuf::from(format!("/Users/{}/Library/Preferences/app", name))).collect()
    }

    #[test]
    fn the_console_user_comes_first_and_the_rest_keep_their_order() {
        let found = dirs(&["other", "Shared", "example", "last"]);
        let ordered = console_user_first(found, Some(Path::new("/Users/example")));
        assert_eq!(ordered, dirs(&["example", "other", "Shared", "last"]));
    }

    #[test]
    fn a_home_that_only_starts_like_the_console_users_home_is_not_moved() {
        let ordered = console_user_first(dirs(&["example2", "example"]), Some(Path::new("/Users/example")));
        assert_eq!(ordered, dirs(&["example", "example2"]));
    }

    #[test]
    fn the_order_stays_without_a_console_user_home_under_users() {
        let found = dirs(&["other", "example"]);
        assert_eq!(console_user_first(found.clone(), None), found);
        assert_eq!(console_user_first(found.clone(), Some(Path::new(""))), found);
        assert_eq!(console_user_first(found.clone(), Some(Path::new("/var/empty"))), found);
    }

    #[test]
    fn the_summary_counts_each_outcome_and_names_an_early_stop() {
        use crate::settings_give_back::Outcome;
        let mut count = GiveBackCount::default();
        for outcome in [Outcome::GaveBack, Outcome::NothingToGiveBack, Outcome::Refused] {
            count.add(outcome);
        }
        assert!(count.summary().ends_with("settings give-back: checked 3 entries of /Users, given back 1, refused 1"));
        count.stopped_early = true;
        assert!(count.summary().ends_with("refused 1, stopped after 10 seconds because a home folder did not answer"));
    }
}

#[cfg(test)]
mod shared_printer_tests {
    use super::*;

    #[test]
    fn the_shared_printer_sends_only_to_a_socket_root_owns() {
        let shared = shared_cups_backend_script();
        assert!(shared.contains(SENDS_TO_ROOT_ONLY));
        assert!(!shared.contains(SENDS_TO_ROOT_OR_CONSOLE_OWNER));
        assert!(cups_backend_script().contains(SENDS_TO_ROOT_OR_CONSOLE_OWNER));
        assert_eq!(shared.replace(SENDS_TO_ROOT_ONLY, SENDS_TO_ROOT_OR_CONSOLE_OWNER), cups_backend_script());
    }
}
