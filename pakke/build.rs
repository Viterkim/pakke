use std::env;

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rustc-check-cfg=cfg(fast)");

    // Forcing all of it inline makes tables up to twice as fast and a wasm file a third bigger, so not for "s" and "z".
    let level = env::var("OPT_LEVEL").unwrap_or_default();
    if ["1", "2", "3"].contains(&level.as_str()) {
        println!("cargo::rustc-cfg=fast");
    }
}
