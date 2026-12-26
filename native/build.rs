fn main() {
    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        println!("cargo:rerun-if-changed=assets/icon.ico");
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/icon.ico")
            .set("FileDescription", "Phuket Switch · 原生工作台")
            .set("ProductName", "Phuket Switch Native")
            .set("OriginalFilename", "phuket-switch.exe")
            .set("CompanyName", "Phuket Switch");
        res.compile()
            .expect("无法生成 Windows 程序资源，请安装 Windows SDK。");
    }
}
