//! Gives the program its icon and version, which Windows shows in the Explorer. A Mac has them in
//! `data/Info.plist` and `data/icon.icns`.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=data/icon.ico");
    // What it builds for, not where this runs.
    if std::env::var_os("CARGO_CFG_WINDOWS").is_none() {
        return;
    }
    let mut resource = winresource::WindowsResource::new();
    resource.set_icon("data/icon.ico").set("ProductName", "Latent").set("FileDescription", "Latent");
    if let Err(error) = resource.compile_for("latent") {
        // Without the tools for it the program works just as well.
        println!("cargo:warning=no icon: {error}");
    }
}
