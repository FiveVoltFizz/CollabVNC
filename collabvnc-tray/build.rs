// Gives the tray's Windows executable the app icon (the server's favicon).
fn main() {
    println!("cargo:rerun-if-changed=collabvnc-tray.rc");
    println!("cargo:rerun-if-changed=../collabvnc-server/web/favicon.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_resource::compile("collabvnc-tray.rc", embed_resource::NONE);
    }
}
