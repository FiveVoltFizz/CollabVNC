// Gives the server's Windows executable the app icon (web/favicon.ico).
fn main() {
    println!("cargo:rerun-if-changed=collabvnc-server.rc");
    println!("cargo:rerun-if-changed=web/favicon.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_resource::compile("collabvnc-server.rc", embed_resource::NONE);
    }
}
