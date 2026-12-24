//! code.arm, which x10-ikvm-fix puts into the BMC's firmware, is what this crate's source builds for the BMC, byte for
//! byte. It is built here again, for its target and by its own Rust (examples/bmc-hold.rs), which CI installs.

#[test]
fn the_code_kept_is_what_the_source_builds() {
    let check = std::process::Command::new(std::env::var("CARGO").expect("cargo sets it"))
        .args(["run", "--quiet", "--locked", "-p", "bmc-hold", "--example", "bmc-hold", "--", "check"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&check.stdout);
    assert!(check.status.success(), "{}", String::from_utf8_lossy(&check.stderr));
    assert!(said.starts_with("ok code.arm is what the source builds with Rust "), "{said}");
}
