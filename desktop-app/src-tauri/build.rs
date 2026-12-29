fn main() {
    println!("cargo:rerun-if-changed=windows/app.manifest");
    println!("cargo:rerun-if-changed=windows/app.asinvoker.manifest");
    println!("cargo:rerun-if-changed=../ui");
    println!("cargo:rerun-if-env-changed=NO_ADMIN_MANIFEST");

    #[cfg(windows)]
    let attrs = {
        let manifest = if std::env::var("NO_ADMIN_MANIFEST").as_deref() == Ok("1") {
            include_str!("windows/app.asinvoker.manifest")
        } else {
            include_str!("windows/app.manifest")
        };
        let win_attrs = tauri_build::WindowsAttributes::new().app_manifest(manifest);
        tauri_build::Attributes::new().windows_attributes(win_attrs)
    };

    #[cfg(not(windows))]
    let attrs = tauri_build::Attributes::new();

    tauri_build::try_build(attrs).expect("failed to configure tauri build");
}
