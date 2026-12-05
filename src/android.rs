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

/// Called by the APK's `android_main` once the activity starts.
pub fn run(android: AndroidApp) {
    android_logger::init_once(
        android_logger::Config::default()
            .with_max_level(log::LevelFilter::Info)
            .with_tag("spotifast"),
    );
    // Panics go to logcat too, where `adb logcat -s spotifast` finds them.
    std::panic::set_hook(Box::new(|info| log::error!("panic: {info}")));
    // rustls reads the system roots from a folder; Android keeps them here,
    // one PEM file per certificate. Set before any thread starts.
    if std::env::var_os("SSL_CERT_DIR").is_none() {
        // SAFETY: no other thread of this process reads the environment yet.
        unsafe { std::env::set_var("SSL_CERT_DIR", "/system/etc/security/cacerts") };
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
