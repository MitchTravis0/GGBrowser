//! Gives the program its icon and the details that Windows shows about it.

fn main() {
    println!("cargo:rerun-if-changed=../../assets/icon.ico");
    #[cfg(windows)]
    winresource::WindowsResource::new()
        .set_icon("../../assets/icon.ico")
        .set("ProductName", "GGBrowser")
        .set("FileDescription", "GGBrowser search service")
        .set("LegalCopyright", "GGBrowser contributors, Apache License 2.0")
        .compile()
        .expect("the Windows SDK is needed for the icon");
}
