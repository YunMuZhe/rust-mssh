fn main() {
    #[cfg(windows)]
    {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/icon.ico");
        res.set("ProductName", "rust-mssh");
        res.set("FileDescription", "rust-mssh 轻量便携多屏 SSH 终端");
        if let Err(err) = res.compile() {
            println!("cargo:warning=Failed to embed Windows icon: {err}");
        }
    }
    println!("cargo:rerun-if-changed=assets/icon.ico");
}
