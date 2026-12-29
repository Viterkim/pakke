use std::env;

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rustc-check-cfg=cfg(fast)");

    // Inlining can double table speed but adds a third to the wasm file. Skip it for "s" and "z".
    if let Ok("1" | "2" | "3") = env::var("OPT_LEVEL").as_deref() {
        println!("cargo::rustc-cfg=fast");
    }
}
