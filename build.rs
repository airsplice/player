//! On Windows the exe carries the app's icon, which GPUI loads for its
//! windows (resource 1), and its title, from `assets/icon.ico`.

fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/icon.ico");
        res.set("ProductName", "Airsplice Player");
        res.set("FileDescription", "Airsplice Player");
        res.compile().expect("embedding the icon in the exe");
    }
}
