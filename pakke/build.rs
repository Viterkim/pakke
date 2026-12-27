use std::env;

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rustc-check-cfg=cfg(fast)");

    // Forcing all of it inline makes tables up to twice as fast and a wasm file a third bigger, so not for "s" and "z".
    if let Ok("1" | "2" | "3") = env::var("OPT_LEVEL").as_deref() {
        println!("cargo::rustc-cfg=fast");
    }
}
