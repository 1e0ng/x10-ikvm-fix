//! For the BMC, the program is its bare bytes, laid out by link.ld.

fn main() {
    println!("cargo:rerun-if-changed=link.ld");
    if std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("arm") {
        let here = std::env::var("CARGO_MANIFEST_DIR").expect("cargo sets it");
        println!("cargo:rustc-link-arg-examples=-T{here}/link.ld");
        println!("cargo:rustc-link-arg-examples=--oformat=binary");
    }
}
