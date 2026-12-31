//! Puts the icon into the program file.
fn main() {
    for f in ["icon.ico", "app.rc", "app.manifest"] {
        println!("cargo:rerun-if-changed=assets/{f}");
    }
    embed_resource::compile("assets/app.rc", embed_resource::NONE).manifest_optional().unwrap();
}
