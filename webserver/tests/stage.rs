//! firmware/lighttpd, which x10-ikvm-fix puts into the BMC's firmware, is this crate's server as its sources are now, and
//! firmware/LICENSES.txt has the licence of everything it is built with (examples/bmc-web-stage.rs).

#[test]
fn the_program_kept_was_built_from_these_sources() {
    let said = std::process::Command::new(std::env::var("CARGO").expect("cargo sets it"))
        .args(["run", "--quiet", "--locked", "-p", "bmc-web", "--example", "bmc-web-stage", "--", "sources"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .unwrap();
    assert!(said.status.success(), "{}", String::from_utf8_lossy(&said.stderr));
}
