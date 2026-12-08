//! Typist's shell: the menu-bar item, the Settings window, the grey-text panel and the keys a
//! suggestion takes. Typist is an accessory app (no Dock icon); the typist itself (typist-engine) runs
//! in its own thread and reaches the shell only through `TypistHost`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use serde_json::Value;
use tauri::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindowBuilder, Wry};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut, ShortcutState};

use crate::core::{grant, settings, typing_apps};

const SETTINGS_SIZE: (f64, f64) = (560.0, 760.0);
/// How often the menu re-reads Accessibility and typing.enabled (a change made in System Settings
/// or by hand in settings.json shows within this).
const POLL: Duration = Duration::from_secs(2);

static TRUSTED: AtomicBool = AtomicBool::new(false);
static BADGED: AtomicBool = AtomicBool::new(false);

struct Tray {
    menu: Menu<Wry>,
    grant: MenuItem<Wry>,
    /// The separator under the grant row, which goes and comes with it.
    sep: PredefinedMenuItem<Wry>,
    grant_shown: bool,
    typing: CheckMenuItem<Wry>,
    /// Turn Off in <app> / on <site>, for the place last typed in; shown only while one is known.
    off: MenuItem<Wry>,
    /// The typing.off entry a click on `off` toggles, as its label names it.
    off_item: Option<String>,
    tray: tauri::tray::TrayIcon<Wry>,
}

#[derive(Default)]
struct Shell {
    tray: Mutex<Option<Tray>>,
}

/// The app's side of the typist. Typist has no card, so `card_live` is always false.
struct TypistHost(AppHandle);

impl typist_engine::completions::TypistHost for TypistHost {
    fn card_live(&self) -> bool {
        false
    }

    fn complete(&self, rules: &str, data: &str) -> (String, String, String) {
        crate::answer::complete(rules, data)
    }

    fn ghost_show(&self, x: f64, top: f64, w: f64, h: f64, what: typist_engine::ghost::Draw) {
        #[cfg(target_os = "macos")]
        crate::ghost_panel::show(&self.0, x, top, w, h, what);
        #[cfg(not(target_os = "macos"))]
        let _ = (x, top, w, h, what);
    }

    fn ghost_hide(&self) {
        #[cfg(target_os = "macos")]
        crate::ghost_panel::hide(&self.0);
    }

    fn take_key(&self, key: typist_engine::completions::Key, take: bool, on_press: Box<dyn Fn() + Send + Sync>) {
        use typist_engine::completions::Key;
        use tauri_plugin_global_shortcut::{Code, Modifiers};
        let sc = match key {
            Key::Tab => Shortcut::new(None, Code::Tab),
            Key::CmdRight => Shortcut::new(Some(Modifiers::SUPER), Code::ArrowRight),
            Key::Esc => Shortcut::new(None, Code::Escape),
        };
        let gs = self.0.global_shortcut();
        if take {
            if gs.is_registered(sc) {
                return;
            }
            let _ = gs.on_shortcut(sc, move |_app, _sc, event| {
                if event.state == ShortcutState::Pressed {
                    on_press()
                }
            });
        } else if gs.is_registered(sc) {
            let _ = gs.unregister(sc);
        }
    }
}

fn trusted() -> bool {
    TRUSTED.load(Ordering::Relaxed)
}

/// The menu's Typing Suggestions: Forward, the grey next words.
fn typing_on() -> bool {
    let s = settings::load(&settings::default_path());
    s.typing_enabled && s.typing_forward
}

fn running() -> bool {
    typist_engine::completions::running(&settings::load(&settings::default_path()))
}

pub fn open_settings(app: &AppHandle) -> tauri::Result<()> {
    if let Some(w) = app.get_webview_window("settings") {
        w.show()?;
        return w.set_focus();
    }
    WebviewWindowBuilder::new(app, "settings", WebviewUrl::App("settings.html".into()))
        .title("Typist Settings")
        .inner_size(SETTINGS_SIZE.0, SETTINGS_SIZE.1)
        .resizable(true)
        .build()?
        .set_focus()
}

/// The menu-bar glyph (icons/tray.svg): a template image, so macOS draws it in the menu bar's own
/// colour. A template drops colour, so the badged icon is not one: its glyph is a grey that reads on
/// light and dark menu bars, under the orange "needs Accessibility" dot.
fn tray_icon(badged: bool) -> tauri::Result<tauri::image::Image<'static>> {
    let icon = tauri::image::Image::from_bytes(include_bytes!("../icons/tray.png"))?;
    if !badged {
        return Ok(icon.to_owned());
    }
    let (w, h) = (icon.width(), icon.height());
    let mut rgba = icon.rgba().to_vec();
    for px in rgba.chunks_exact_mut(4) {
        px[..3].copy_from_slice(&[142, 142, 147]);
    }
    grant::badge(&mut rgba, w, h);
    Ok(tauri::image::Image::new_owned(rgba, w, h))
}

/// The macOS prompt (it also lists Typist in the pane), then the exact pane. Changes no grant.
pub fn ask_accessibility() -> Result<(), String> {
    prompt_accessibility();
    crate::commands::open_accessibility()
}

#[cfg(target_os = "macos")]
fn prompt_accessibility() {
    use std::ffi::c_void;
    #[link(name = "ApplicationServices", kind = "framework")]
    extern "C" {
        static kAXTrustedCheckOptionPrompt: *const c_void;
        fn AXIsProcessTrustedWithOptions(options: *const c_void) -> u8;
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        static kCFBooleanTrue: *const c_void;
        static kCFTypeDictionaryKeyCallBacks: u8;
        static kCFTypeDictionaryValueCallBacks: u8;
        fn CFDictionaryCreate(
            alloc: *const c_void, keys: *const *const c_void, values: *const *const c_void, n: isize,
            key_cb: *const c_void, value_cb: *const c_void,
        ) -> *const c_void;
        fn CFRelease(p: *const c_void);
    }
    // SAFETY: the keys and values are CF constants; the callbacks are CF's own statics, passed by
    // address only; the dictionary is released after the call.
    unsafe {
        let keys = [kAXTrustedCheckOptionPrompt];
        let values = [kCFBooleanTrue];
        let d = CFDictionaryCreate(
            std::ptr::null(), keys.as_ptr(), values.as_ptr(), 1,
            &kCFTypeDictionaryKeyCallBacks as *const u8 as *const c_void, &kCFTypeDictionaryValueCallBacks as *const u8 as *const c_void,
        );
        AXIsProcessTrustedWithOptions(d);
        if !d.is_null() {
            CFRelease(d);
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn prompt_accessibility() {}

fn build_tray(app: &AppHandle) -> tauri::Result<()> {
    let grant = MenuItem::with_id(app, "grant", "Turn On Accessibility…", true, None::<&str>)?;
    let typing = CheckMenuItem::with_id(app, "typing", "Typing Suggestions", true, typing_on(), None::<&str>)?;
    let off = MenuItem::with_id(app, "off", "Turn Off Here", true, None::<&str>)?;
    let settings = MenuItem::with_id(app, "settings", "Settings…", true, Some("Command+,"))?;
    let quit = MenuItem::with_id(app, "quit", "Quit Typist", true, Some("Command+Q"))?;
    let sep = PredefinedMenuItem::separator(app)?;
    let menu = Menu::with_items(app, &[&grant, &sep, &typing, &settings, &PredefinedMenuItem::separator(app)?, &quit])?;
    let tray = TrayIconBuilder::with_id("typist")
        .icon_templated(tray_icon(false)?)
        .menu(&menu)
        .tooltip("Typist")
        .on_menu_event(|app, e| match e.id().as_ref() {
            "grant" => {
                let _ = ask_accessibility();
            }
            "typing" => {
                let on = !typing_on();
                let mut set = serde_json::Map::new();
                set.insert("typing.forward".into(), Value::Bool(on));
                // typing.enabled has no row since Forward and Backward; this is what turns it back on.
                if on {
                    set.insert("typing.enabled".into(), Value::Bool(true));
                }
                let _ = settings::update(&settings::default_path(), &set);
                refresh(app);
            }
            "off" => {
                let item = app.state::<Shell>().tray.lock().unwrap().as_ref().and_then(|t| t.off_item.clone());
                if let Some(item) = item {
                    let path = settings::default_path();
                    let next = typing_apps::toggled(&settings::load(&path).typing_off, &item);
                    let mut set = serde_json::Map::new();
                    set.insert("typing.off".into(), Value::String(next));
                    let _ = settings::update(&path, &set);
                }
                refresh(app);
            }
            "settings" => {
                let _ = open_settings(app);
            }
            "quit" => app.exit(0),
            _ => {}
        })
        .build(app)?;
    *app.state::<Shell>().tray.lock().unwrap() = Some(Tray { menu, grant, sep, grant_shown: true, typing, off, off_item: None, tray });
    refresh(app);
    Ok(())
}

/// The menu shows the real Accessibility state and switch: the grant row only while it is missing.
fn refresh(app: &AppHandle) {
    let on = typing_on();
    let view = grant::tray(trusted(), !running());
    if let Some(t) = app.state::<Shell>().tray.lock().unwrap().as_mut() {
        if let Some(text) = view.item {
            let _ = t.grant.set_text(text);
        }
        if t.grant_shown != view.item.is_some() {
            let done = if view.item.is_some() { t.menu.insert_items(&[&t.grant, &t.sep], 0) } else { t.menu.remove(&t.grant).and_then(|_| t.menu.remove(&t.sep)) };
            if done.is_ok() {
                t.grant_shown = view.item.is_some();
            }
        }
        let _ = t.typing.set_checked(on);
        let row = if running() { typist_engine::completions::last_place() } else { None }
            .map(|here| typing_apps::menu_row(&settings::load(&settings::default_path()).typing_off, &here));
        if let Some((label, _)) = &row {
            let _ = t.off.set_text(label);
        }
        let item = row.map(|(_, item)| item);
        let moved = if t.off_item.is_some() == item.is_some() {
            Ok(())
        } else if item.is_some() {
            // Just under Typing Suggestions, which sits below the grant row and its separator while they show.
            t.menu.insert(&t.off, if t.grant_shown { 3 } else { 1 })
        } else {
            t.menu.remove(&t.off)
        };
        if moved.is_ok() {
            t.off_item = item;
        }
        let _ = t.tray.set_tooltip(Some(view.tooltip));
        // Redrawn only on a change, so the 2 s poll never flickers the menu-bar icon.
        if BADGED.swap(view.badge, Ordering::Relaxed) != view.badge {
            let icon = tray_icon(view.badge).ok();
            let _ = if view.badge { t.tray.set_icon(icon) } else { t.tray.set_icon_templated(icon) };
        }
    }
}

fn spawn_poll(app: AppHandle) {
    std::thread::spawn(move || {
        let platform = crate::selection::current();
        loop {
            TRUSTED.store(platform.trusted(), Ordering::Relaxed);
            let h = app.clone();
            let _ = app.run_on_main_thread(move || refresh(&h));
            std::thread::sleep(POLL);
        }
    });
}

#[tauri::command]
fn settings_get() -> Value {
    crate::commands::view()
}

#[tauri::command]
fn settings_set(data: Value, app: AppHandle) -> Result<Value, Value> {
    let r = crate::commands::set(&data);
    refresh(&app);
    r
}

#[tauri::command]
fn status() -> Value {
    crate::commands::status(trusted())
}

#[tauri::command]
fn open_accessibility() -> Result<(), String> {
    ask_accessibility()
}

/// Off the UI thread: the Keychain write runs /usr/bin/security.
#[tauri::command]
async fn chat_api_key(key: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || crate::commands::chat_api_key(&key)).await.map_err(|e| e.to_string())?
}

pub fn run() {
    TRUSTED.store(crate::selection::current().trusted(), Ordering::Relaxed);
    let builder = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            let _ = open_settings(app);
        }))
        .plugin(tauri_plugin_global_shortcut::Builder::new().build());
    #[cfg(target_os = "macos")]
    let builder = builder.plugin(tauri_nspanel::init());
    let app = builder
        .manage(Shell::default())
        .invoke_handler(tauri::generate_handler![settings_get, settings_set, status, open_accessibility, chat_api_key])
        .setup(|app| {
            #[cfg(target_os = "macos")]
            app.set_activation_policy(tauri::ActivationPolicy::Accessory);
            let handle = app.handle().clone();
            build_tray(&handle)?;
            spawn_poll(handle.clone());
            typist_engine::completions::spawn(std::sync::Arc::new(TypistHost(handle.clone())));
            // First launch, or the grant was lost while Typist was closed: Settings shows the
            // Accessibility row with its button.
            if !trusted() {
                open_settings(&handle)?;
            }
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building Typist");
    // Closing Settings leaves Typist in the menu bar.
    app.run(|_app, event| {
        if let tauri::RunEvent::ExitRequested { api, code, .. } = event {
            if code.is_none() {
                api.prevent_exit();
            }
        }
    });
}
