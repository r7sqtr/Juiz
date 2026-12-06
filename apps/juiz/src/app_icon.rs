//! The Dock icon when Juiz runs outside its app bundle, as `cargo run` does. A bundled app shows the icon of its
//! bundle instead.

/// Shows the bundled icon image in the Dock unless Juiz runs from an app bundle.
#[cfg(target_os = "macos")]
pub fn install() {
    use objc2::AllocAnyThread as _;

    let Some(marker) = objc2::MainThreadMarker::new() else {
        return;
    };
    if objc2_foundation::NSBundle::mainBundle().bundleIdentifier().is_some() {
        return;
    }
    let data = objc2_foundation::NSData::with_bytes(include_bytes!("../assets/app-icon.png"));
    let Some(image) = objc2_app_kit::NSImage::initWithData(objc2_app_kit::NSImage::alloc(), &data) else {
        return;
    };
    let application = objc2_app_kit::NSApplication::sharedApplication(marker);
    unsafe { application.setApplicationIconImage(Some(&image)) };
}

/// Does nothing: other platforms take the icon from the window or the desktop entry.
#[cfg(not(target_os = "macos"))]
pub fn install() {}
