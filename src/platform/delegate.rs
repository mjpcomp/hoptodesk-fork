use std::{ffi::c_void, rc::Rc};

#[cfg(target_os = "macos")]
use cocoa::{
    appkit::{NSApp, NSApplication, NSApplicationActivationPolicy::*, NSMenu, NSMenuItem},
    base::{id, nil, YES},
    foundation::{NSAutoreleasePool, NSString, NSUInteger},
};
use objc::runtime::{Class, NO};
use objc::{
    class,
    declare::ClassDecl,
    msg_send,
    runtime::{Object, Sel, BOOL},
    sel, sel_impl,
};
use wireui::{make_args, Host};

use hbb_common::log;

static APP_HANDLER_IVAR: &str = "GoDeskAppHandler";

const TERMINATE_TAG: u32 = 0;
const SHOW_ABOUT_TAG: u32 = 1;
const SHOW_SETTINGS_TAG: u32 = 2;
const RUN_ME_TAG: u32 = 3;
const AWAKE: u32 = 4;
const INTERNET_EVENT_CLASS: u32 = 0x4755524c;
const AE_GET_URL: u32 = 0x4755524c;

pub trait AppHandler {
    fn command(&mut self, cmd: u32);
}

struct DelegateState {
    handler: Option<Box<dyn AppHandler>>,
}

impl DelegateState {
    fn command(&mut self, command: u32) {
        if command == TERMINATE_TAG {
            unsafe {
                let () = msg_send!(NSApp(), terminate: nil);
            }
        } else if let Some(inner) = self.handler.as_mut() {
            inner.command(command)
        }
    }
}

static mut LAUNCHED: bool = false;

static NO_ACTIVATE_ON_LAUNCH: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

pub fn set_no_activate_on_launch() {
    NO_ACTIVATE_ON_LAUNCH.store(true, std::sync::atomic::Ordering::SeqCst);
}

static KEEP_DOCK_HIDDEN: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

pub fn keep_dock_hidden() {
    KEEP_DOCK_HIDDEN.store(true, std::sync::atomic::Ordering::SeqCst);
    crate::platform::macos::hide_dock();
}

fn is_app_link(url: &str) -> bool {
    url.split_once("://").map_or(false, |(scheme, _)| {
        let mut chars = scheme.chars();
        chars.next().map_or(false, |c| c.is_ascii_alphabetic())
            && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    })
}

pub fn activate_main_window_process() {
    let Some(pid) = crate::ipc::url_listener_pid() else {
        return;
    };
    if pid == std::process::id() {
        return;
    }
    unsafe {
        let (Some(running_cls), Some(bundle_cls)) =
            (Class::get("NSRunningApplication"), Class::get("NSBundle"))
        else {
            return;
        };
        let app: id = msg_send![running_cls, runningApplicationWithProcessIdentifier: pid as i32];
        if app == nil {
            return;
        }
        let bundle: id = msg_send![bundle_cls, mainBundle];
        let own_id: id = msg_send![bundle, bundleIdentifier];
        let app_id: id = msg_send![app, bundleIdentifier];
        if own_id == nil || app_id == nil {
            return;
        }
        let same_app: BOOL = msg_send![app_id, isEqualToString: own_id];
        if same_app == NO {
            return;
        }
        let all_windows_ignoring_other_apps: NSUInteger = (1 << 0) | (1 << 1);
        let _: BOOL = msg_send![app, activateWithOptions: all_windows_ignoring_other_apps];
    }
}

fn runs_in_background_process() -> bool {
    matches!(
        std::env::args().nth(1).as_deref(),
        Some("--server" | "--tray")
    )
}

fn reapply_hidden_dock() {
    if KEEP_DOCK_HIDDEN.load(std::sync::atomic::Ordering::SeqCst) {
        crate::platform::macos::hide_dock();
    }
}

pub fn open_in_main_window(url: String) {
    if url == crate::ipc::IPC_ACTION_CLOSE {
        return;
    }
    if !url.is_empty() {
        if is_app_link(&url) {
            crate::open_url_in_new_window(url);
        }
        return;
    }
    dispatch::Queue::main().exec_async(|| unsafe {
        log::info!("Open request: showing the main window");
        restore_app_windows();
        awake_main_window();
    });
}

unsafe fn restore_app_windows() {
    let app = NSApp();
    let windows: id = msg_send![app, windows];
    if windows != nil {
        let count: NSUInteger = msg_send![windows, count];
        for i in 0..count {
            let window: id = msg_send![windows, objectAtIndex: i];
            let minimized: BOOL = msg_send![window, isMiniaturized];
            if minimized != NO {
                let () = msg_send![window, deminiaturize: nil];
            }
        }
    }
    let () = msg_send![app, unhide: nil];
    let () = msg_send![app, activateIgnoringOtherApps: YES];
}

unsafe fn awake_main_window() {
    let Some(cls) = Class::get("AppDelegate") else {
        return;
    };
    let delegate: *mut Object = msg_send![NSApp(), delegate];
    if delegate.is_null() {
        return;
    }
    let is_ours: BOOL = msg_send![delegate, isKindOfClass: cls];
    if is_ours == NO {
        log::warn!("Open request: the app delegate is not ours, window state left to AppKit");
        return;
    }
    let inner: *mut c_void = *(&*delegate).get_ivar(APP_HANDLER_IVAR);
    if inner.is_null() {
        return;
    }
    (*(inner as *mut DelegateState)).command(AWAKE);
}

impl AppHandler for Rc<Host> {
    fn command(&mut self, cmd: u32) {
        if cmd == SHOW_ABOUT_TAG {
            let _ = self.call_function("awake", &make_args![]);
            let _ = self.call_function("showAbout", &make_args![]);
        } else if cmd == SHOW_SETTINGS_TAG {
            let _ = self.call_function("awake", &make_args![]);
            let _ = self.call_function("showSettings", &make_args![]);
        } else if cmd == AWAKE {
            let _ = self.call_function("awake", &make_args![]);
        }
    }
}

// https://github.com/xi-editor/druid/blob/master/druid-shell/src/platform/mac/application.rs
unsafe fn set_delegate(handler: Option<Box<dyn AppHandler>>) {
    let Some(mut decl) = ClassDecl::new("AppDelegate", class!(NSObject)) else {
        log::error!("Failed to new AppDelegate");
        return;
    };
    decl.add_ivar::<*mut c_void>(APP_HANDLER_IVAR);

    decl.add_method(
        sel!(applicationDidFinishLaunching:),
        application_did_finish_launching as extern "C" fn(&mut Object, Sel, id),
    );

    decl.add_method(
        sel!(applicationShouldOpenUntitledFile:),
        application_should_handle_open_untitled_file as extern "C" fn(&mut Object, Sel, id) -> BOOL,
    );

    decl.add_method(
        sel!(applicationDidBecomeActive:),
        application_did_become_active as extern "C" fn(&mut Object, Sel, id) -> BOOL,
    );

    decl.add_method(
        sel!(applicationDidUnhide:),
        application_did_become_unhide as extern "C" fn(&mut Object, Sel, id) -> BOOL,
    );

    decl.add_method(
        sel!(applicationShouldHandleReopen:),
        application_should_handle_reopen as extern "C" fn(&mut Object, Sel, id) -> BOOL,
    );

    decl.add_method(
        sel!(applicationShouldTerminate:),
        application_should_terminate as extern "C" fn(&mut Object, Sel, id) -> u64,
    );

    decl.add_method(
        sel!(applicationWillTerminate:),
        application_will_terminate as extern "C" fn(&mut Object, Sel, id) -> BOOL,
    );

    decl.add_method(
        sel!(handleMenuItem:),
        handle_menu_item as extern "C" fn(&mut Object, Sel, id),
    );
    decl.add_method(
        sel!(application:openURLs:),
        handle_open_urls as extern "C" fn(&Object, Sel, id, id) -> (),
    );
    let decl = decl.register();
    let delegate: id = msg_send![decl, alloc];
    let () = msg_send![delegate, init];
    let state = DelegateState { handler };
    let handler_ptr = Box::into_raw(Box::new(state));
    (*delegate).set_ivar(APP_HANDLER_IVAR, handler_ptr as *mut c_void);
    // Set the url scheme handler
    let Some(cls) = Class::get("NSAppleEventManager") else {
        log::error!("Failed to get NSAppleEventManager");
        return;
    };
    let manager: *mut Object = msg_send![cls, sharedAppleEventManager];
    let _: () = msg_send![manager,
                              setEventHandler: delegate
                              andSelector: sel!(handleEvent:withReplyEvent:)
                              forEventClass: INTERNET_EVENT_CLASS
                              andEventID: AE_GET_URL];
    let () = msg_send![NSApp(), setDelegate: delegate];
}

extern "C" fn application_did_finish_launching(_this: &mut Object, _: Sel, _notification: id) {
    unsafe {
        LAUNCHED = true;
    }
    reapply_hidden_dock();
    if !NO_ACTIVATE_ON_LAUNCH.load(std::sync::atomic::Ordering::SeqCst) {
        unsafe {
            let () = msg_send![NSApp(), activateIgnoringOtherApps: YES];
        }
    }
}

extern "C" fn application_should_handle_open_untitled_file(
    this: &mut Object,
    _: Sel,
    _sender: id,
) -> BOOL {
    unsafe {
        if !LAUNCHED {
            return YES;
        }
        crate::platform::macos::handle_application_should_open_untitled_file();
        let inner: *mut c_void = *this.get_ivar(APP_HANDLER_IVAR);
        let inner = &mut *(inner as *mut DelegateState);
        (*inner).command(AWAKE);
    }
    YES
}

extern "C" fn application_should_handle_reopen(_this: &mut Object, _: Sel, _sender: id) -> BOOL {
    YES
}

extern "C" fn application_did_become_active(_this: &mut Object, _: Sel, _sender: id) -> BOOL {
    reapply_hidden_dock();
    YES
}

extern "C" fn application_did_become_unhide(_this: &mut Object, _: Sel, _sender: id) -> BOOL {
    YES
}

extern "C" fn application_should_terminate(_this: &mut Object, _: Sel, _sender: id) -> u64 {
    std::process::exit(0);
}

extern "C" fn application_will_terminate(_this: &mut Object, _: Sel, _sender: id) -> BOOL {
    YES
}

/// This handles menu items in the case that all windows are closed.
extern "C" fn handle_menu_item(this: &mut Object, _: Sel, item: id) {
    unsafe {
        let tag: isize = msg_send![item, tag];
        let tag = tag as u32;
        if tag == RUN_ME_TAG {
            crate::run_me(Vec::<String>::new()).ok();
        } else {
            let inner: *mut c_void = *this.get_ivar(APP_HANDLER_IVAR);
            let inner = &mut *(inner as *mut DelegateState);
            (*inner).command(tag as u32);
        }
    }
}

#[no_mangle]
extern "C" fn handle_open_urls(_self: &Object, _cmd: Sel, _: id, urls: id) -> () {
    use cocoa::foundation::NSArray;
    use cocoa::foundation::NSURL;
    use std::ffi::CStr;
    unsafe {
        for i in 0..urls.count() {
            let theurl = CStr::from_ptr(urls.objectAtIndex(i).absoluteString().UTF8String())
                .to_string_lossy()
                .into_owned();
            log::debug!("URL received with the scheme {}", theurl.split(':').next().unwrap_or_default());
            std::thread::spawn(move || crate::handle_url_scheme(theurl));
        }
    }
    if runs_in_background_process() {
        crate::platform::macos::hide_dock();
    }
}

// Customize the service opening logic.
#[no_mangle]
fn service_should_handle_reopen(
    _obj: &Object,
    _sel: Sel,
    _sender: id,
    _has_visible_windows: BOOL,
) -> BOOL {
    log::debug!("Invoking the main hoptodesk process");
    std::thread::spawn(move || crate::handle_url_scheme("".to_string()));
    activate_main_window_process();
    crate::platform::macos::hide_dock();
    // Prevent default logic.
    NO
}

unsafe fn make_menu_item(title: &str, key: &str, tag: u32) -> *mut Object {
    let title = NSString::alloc(nil).init_str(title);
    let action = sel!(handleMenuItem:);
    let key = NSString::alloc(nil).init_str(key);
    let object = NSMenuItem::alloc(nil)
        .initWithTitle_action_keyEquivalent_(title, action, key)
        .autorelease();
    let () = msg_send![object, setTag: tag];
    object
}

pub fn make_menubar(host: Rc<Host>, is_index: bool) {
    unsafe {
        let _pool = NSAutoreleasePool::new(nil);
        set_delegate(Some(Box::new(host)));
        let menubar = NSMenu::new(nil).autorelease();
        let app_menu_item = NSMenuItem::new(nil).autorelease();
        menubar.addItem_(app_menu_item);
        let app_menu = NSMenu::new(nil).autorelease();

        if !is_index {
            let new_item = make_menu_item("New Window", "n", RUN_ME_TAG);
            app_menu.addItem_(new_item);
        } else {
            // When app launched without argument, is the main panel.
            let about_item = make_menu_item("About", "", SHOW_ABOUT_TAG);
            app_menu.addItem_(about_item);
            let separator = NSMenuItem::separatorItem(nil).autorelease();
            app_menu.addItem_(separator);
            let settings_item = make_menu_item("Settings", "s", SHOW_SETTINGS_TAG);
            app_menu.addItem_(settings_item);
        }
        let separator = NSMenuItem::separatorItem(nil).autorelease();
        app_menu.addItem_(separator);
        let quit_item = make_menu_item(
            &format!("Quit {}", crate::get_app_name()),
            "q",
            TERMINATE_TAG,
        );
        app_menu_item.setSubmenu_(app_menu);
        app_menu.addItem_(quit_item);
        NSApp().setMainMenu_(menubar);
    }
}

pub fn show_dock() {
    unsafe {
        NSApp().setActivationPolicy_(NSApplicationActivationPolicyRegular);
    }
}
