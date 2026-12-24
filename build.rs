fn main() {
    slint_build::compile("ui/app.slint").unwrap();
    // The icon and the version that Windows shows for the exe file.
    if std::env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "windows") {
        winresource::WindowsResource::new().set_icon("ui/app.ico").compile().unwrap();
    }
}
