fn main() {
    println!("cargo:rerun-if-changed=assets/glide.rc");
    println!("cargo:rerun-if-changed=assets/glide.ico");
    println!("cargo:rerun-if-changed=assets/glide.manifest");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_resource::compile("assets/glide.rc", embed_resource::NONE).manifest_required().unwrap();
    }
}
