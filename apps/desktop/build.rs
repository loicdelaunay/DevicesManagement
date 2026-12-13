fn main() {
    slint_build::compile("ui/tray.slint").expect("compilation de l'icône de zone de notification");
    #[cfg(windows)]
    {
        let mut res = winresource::WindowsResource::new();
        if std::path::Path::new("assets/icon.ico").exists() {
            res.set_icon("assets/icon.ico");
        }
        res.set("ProductName", "Relais");
        res.set("FileDescription", "Relais");
        let _ = res.compile();
    }
}
