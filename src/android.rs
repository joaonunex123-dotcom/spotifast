//! Android: Spotifast in one NativeActivity window.
//!
//! The desktop entry point (`src/entrypoint.rs`) also runs a tray, a single
//! instance lock, self-update and the window shell; none of those exist on a
//! phone. This runs the same `App` straight inside eframe, with its folders
//! in the app's private storage, and raises the on-screen keyboard while a
//! text field has focus.

pub use egui_winit::winit::platform::android::activity::AndroidApp;

use crate::app::{App, AppOptions};
use crate::paths::AppDirs;

/// The log goes to logcat, and its last lines stay in memory so the app
/// can copy them for a bug report: a phone has no log file to open.
struct PhoneLog {
    logcat: android_logger::AndroidLogger,
    recent: std::sync::Mutex<std::collections::VecDeque<String>>,
}

static PHONE_LOG: std::sync::OnceLock<&'static PhoneLog> = std::sync::OnceLock::new();
const RECENT_LINES: usize = 400;

impl PhoneLog {
    fn install() {
        let log: &'static PhoneLog = Box::leak(Box::new(PhoneLog {
            logcat: android_logger::AndroidLogger::new(
                android_logger::Config::default()
                    .with_max_level(log::LevelFilter::Debug)
                    .with_tag("spotifast"),
            ),
            recent: Default::default(),
        }));
        if log::set_logger(log).is_ok() {
            log::set_max_level(log::LevelFilter::Debug);
            let _ = PHONE_LOG.set(log);
        }
    }

    /// The app's own debug lines, librespot's information, and warnings
    /// from everything else.
    fn wanted(metadata: &log::Metadata) -> bool {
        let target = metadata.target();
        let level = metadata.level();
        if target.starts_with("spotifast") {
            level <= log::Level::Debug
        } else if target.starts_with("librespot") {
            level <= log::Level::Info
        } else {
            level <= log::Level::Warn
        }
    }
}

impl log::Log for PhoneLog {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        Self::wanted(metadata)
    }

    fn log(&self, record: &log::Record) {
        if !Self::wanted(record.metadata()) {
            return;
        }
        self.logcat.log(record);
        let line = format!("{} {}: {}", record.level(), record.target(), record.args());
        if let Ok(mut recent) = self.recent.lock() {
            if recent.len() == RECENT_LINES {
                recent.pop_front();
            }
            recent.push_back(line);
        }
    }

    fn flush(&self) {}
}

/// Copies the log's last lines to the clipboard, for a bug report.
pub fn copy_recent_log() {
    let text = PHONE_LOG
        .get()
        .and_then(|log| log.recent.lock().ok())
        .map(|recent| recent.iter().cloned().collect::<Vec<_>>().join("\n"))
        .unwrap_or_default();
    set_clipboard_text(&format!(
        "Spotifast {} (Android)\n{text}",
        env!("CARGO_PKG_VERSION")
    ));
}

/// Called by the APK's `android_main` once the activity starts.
pub fn run(android: AndroidApp) {
    PhoneLog::install();
    // Panics go to logcat too, where `adb logcat -s spotifast` finds them.
    std::panic::set_hook(Box::new(|info| log::error!("panic: {info}")));
    // rustls reads the system roots from a folder; Android keeps them here,
    // one PEM file per certificate. Set before any thread starts.
    if std::env::var_os("SSL_CERT_DIR").is_none() {
        // SAFETY: no other thread of this process reads the environment yet.
        unsafe { std::env::set_var("SSL_CERT_DIR", "/system/etc/security/cacerts") };
    }
    // librespot keeps each song it streams in a temporary file, and Rust's
    // temporary folder on Android is /data/local/tmp, which an app cannot
    // write. The app's own cache folder takes its place.
    if let Some(tmp) = android.internal_data_path().map(|path| path.join("tmp")) {
        let _ = std::fs::create_dir_all(&tmp);
        // SAFETY: as above, before any other thread.
        unsafe { std::env::set_var("TMPDIR", &tmp) };
    }

    let base = android
        .internal_data_path()
        .unwrap_or_else(|| std::path::PathBuf::from("/data/local/tmp/spotifast"));
    let dirs = AppDirs {
        config: base.join("config"),
        state: base.join("state"),
        cache: android
            .internal_data_path()
            .map(|path| path.join("cache"))
            .unwrap_or_else(|| base.join("cache")),
    };
    if let Err(error) = dirs.ensure() {
        log::warn!("unable to create the application directories: {error}");
    }

    crate::sink::name_in_mixers();
    let waker = crate::backend::Waker::default();
    let settings = crate::settings::Settings::load(&dirs.settings_file());
    crate::emoji::install(false);
    let options = AppOptions {
        restore_sign_in: true,
        media_controls: false,
        tray: false,
        autostart: false,
    };
    let mut app = App::new(&waker, dirs, settings, options);
    app.load_custom_themes(&waker);

    let native = eframe::NativeOptions {
        android_app: Some(android.clone()),
        ..Default::default()
    };
    let result = eframe::run_native(
        "Spotifast",
        native,
        Box::new(move |cc| {
            waker.attach(&cc.egui_ctx);
            app.attach(&cc.egui_ctx);
            Ok(Box::new(Window {
                app,
                android,
                keyboard: false,
            }))
        }),
    );
    if let Err(error) = result {
        log::error!("Native window failed: {error}");
    }
}

/// The text on Android's clipboard. egui has no clipboard on Android, and
/// a NativeActivity gets no paste from the keyboard, so the sign-in screen
/// pastes with a button through this.
pub fn clipboard_text() -> Option<String> {
    use jni::objects::{JObject, JString};
    let context = ndk_context::android_context();
    // SAFETY: ndk-context holds the process's JavaVM and an android.content.Context.
    let vm = unsafe { jni::JavaVM::from_raw(context.vm().cast()) }.ok()?;
    let mut env = vm.attach_current_thread().ok()?;
    let activity = unsafe { JObject::from_raw(context.context().cast()) };
    let mut read = || -> jni::errors::Result<Option<String>> {
        let service = env.new_string("clipboard")?;
        let manager = env
            .call_method(
                &activity,
                "getSystemService",
                "(Ljava/lang/String;)Ljava/lang/Object;",
                &[(&service).into()],
            )?
            .l()?;
        if manager.is_null() {
            return Ok(None);
        }
        let clip = env
            .call_method(&manager, "getPrimaryClip", "()Landroid/content/ClipData;", &[])?
            .l()?;
        if clip.is_null() {
            return Ok(None);
        }
        let item = env
            .call_method(
                &clip,
                "getItemAt",
                "(I)Landroid/content/ClipData$Item;",
                &[0.into()],
            )?
            .l()?;
        let text = env
            .call_method(
                &item,
                "coerceToText",
                "(Landroid/content/Context;)Ljava/lang/CharSequence;",
                &[(&activity).into()],
            )?
            .l()?;
        if text.is_null() {
            return Ok(None);
        }
        let text = env
            .call_method(&text, "toString", "()Ljava/lang/String;", &[])?
            .l()?;
        let text: String = env.get_string(&JString::from(text))?.into();
        Ok(Some(text))
    };
    let text = read();
    if env.exception_check().unwrap_or(false) {
        let _ = env.exception_clear();
    }
    text.ok().flatten()
}

/// Puts `text` on Android's clipboard, for egui's Copy, which has no
/// clipboard of its own on Android.
fn set_clipboard_text(text: &str) {
    use jni::objects::{JObject, JValue};
    let context = ndk_context::android_context();
    // SAFETY: as in `clipboard_text`.
    let Ok(vm) = (unsafe { jni::JavaVM::from_raw(context.vm().cast()) }) else {
        return;
    };
    let Ok(mut env) = vm.attach_current_thread() else {
        return;
    };
    let activity = unsafe { JObject::from_raw(context.context().cast()) };
    let mut write = || -> jni::errors::Result<()> {
        let service = env.new_string("clipboard")?;
        let manager = env
            .call_method(
                &activity,
                "getSystemService",
                "(Ljava/lang/String;)Ljava/lang/Object;",
                &[(&service).into()],
            )?
            .l()?;
        if manager.is_null() {
            return Ok(());
        }
        let label = env.new_string("Spotifast")?;
        let text = env.new_string(text)?;
        let clip = env
            .call_static_method(
                "android/content/ClipData",
                "newPlainText",
                "(Ljava/lang/CharSequence;Ljava/lang/CharSequence;)Landroid/content/ClipData;",
                &[JValue::Object(&label), JValue::Object(&text)],
            )?
            .l()?;
        env.call_method(
            &manager,
            "setPrimaryClip",
            "(Landroid/content/ClipData;)V",
            &[JValue::Object(&clip)],
        )?;
        Ok(())
    };
    if write().is_err() {
        log::warn!("could not copy to the clipboard");
    }
    if env.exception_check().unwrap_or(false) {
        let _ = env.exception_clear();
    }
}

struct Window {
    app: App,
    android: AndroidApp,
    /// Whether the on-screen keyboard was last asked to show.
    keyboard: bool,
}

impl Window {
    /// `whole` less the system bars, from the content rect Android reports
    /// in pixels. Before it reports one, a status bar's worth at the top.
    fn safe_rect(&self, whole: egui::Rect, pixels_per_point: f32) -> egui::Rect {
        let content = self.android.content_rect();
        if content.right <= content.left || content.bottom <= content.top {
            return egui::Rect::from_min_max(whole.min + egui::vec2(0.0, 32.0), whole.max);
        }
        let to_points = |pixels: i32| pixels as f32 / pixels_per_point;
        let rect = egui::Rect::from_min_max(
            egui::pos2(to_points(content.left), to_points(content.top)),
            egui::pos2(to_points(content.right), to_points(content.bottom)),
        );
        let safe = rect.intersect(whole);
        if safe.width() < 100.0 || safe.height() < 100.0 {
            whole
        } else {
            safe
        }
    }
}

impl eframe::App for Window {
    /// As on the desktop: egui's zoom must not override the app's own.
    fn persist_egui_memory(&self) -> bool {
        false
    }

    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.app.background_frame(ctx);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        // The window runs under the status and navigation bars; the app
        // draws inside what they leave, over a ground of its own colour.
        let whole = ui.max_rect();
        ui.painter().rect_filled(whole, 0.0, self.app.palette.window);
        let inner = self.safe_rect(whole, ui.ctx().pixels_per_point());
        ui.scope_builder(egui::UiBuilder::new().max_rect(inner), |ui| {
            self.app.frame_ui(ui);
        });
        // egui's Copy goes nowhere on Android; hand it to the system.
        let copied: Vec<String> = ui.ctx().output(|output| {
            output
                .commands
                .iter()
                .filter_map(|command| match command {
                    egui::OutputCommand::CopyText(text) => Some(text.clone()),
                    _ => None,
                })
                .collect()
        });
        if let Some(text) = copied.last() {
            set_clipboard_text(text);
        }
        // NativeActivity never raises the keyboard by itself.
        let wants = ui.ctx().egui_wants_keyboard_input();
        if wants != self.keyboard {
            if wants {
                self.android.show_soft_input(true);
            } else {
                self.android.hide_soft_input(true);
            }
            self.keyboard = wants;
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.app.save_state();
        self.app.flush_files();
    }
}
