//! Embed assets/rustboard.ico as the Windows executable icon.

fn main() {
    println!("cargo:rerun-if-changed=assets/rustboard.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut resource = winresource::WindowsResource::new();
        resource.set_icon("assets/rustboard.ico");
        if let Err(error) = resource.compile() {
            // A missing resource compiler should not block a build; the
            // window and tray still get their icon at run time.
            println!("cargo:warning=could not embed the exe icon: {error}");
        }
    }
}
