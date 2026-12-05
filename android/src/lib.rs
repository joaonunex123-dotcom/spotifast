//! The APK's entry point. Everything else is the `spotifast` library.

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
fn android_main(app: spotifast::android::AndroidApp) {
    spotifast::android::run(app);
}
