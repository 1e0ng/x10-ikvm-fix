//! The server built for the BMC, kept in the repository: firmware/lighttpd, which x10-ikvm-fix puts into the BMC's
//! firmware, so that the image is the same bytes wherever it is made, with no C compiler for the BMC needed there.
//!
//!     cargo run -p bmc-web --example bmc-web-stage               # built and kept, after a change here
//!     cargo run -p bmc-web --example bmc-web-stage -- check      # built again and compared with the one kept
//!     cargo run -p bmc-web --example bmc-web-stage -- sources    # whether these are the sources it was built from
//!
//! CI asks the last (tests/stage.rs), not whether a build is the same bytes: another version of clang makes others of the
//! C in ring. The sources are kept as a SHA-256 beside the program: this crate's own, the packages it is built with and
//! their versions, its profile, and how it is built. So are those packages' licences, firmware/LICENSES.txt.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use ring::digest::{Context, SHA256};
use serde_json::Value;

const RUST: &str = "1.99.1";
const TARGET: &str = "armv5te-unknown-linux-musleabi";
const PROFILE: &str = "webserver";
/// In place of hold/'s for the same target, which has no C library (.cargo/config.toml).
const FLAGS: &str = "-Clink-self-contained=yes";
const HERE: &str = env!("CARGO_MANIFEST_DIR");
const KEPT: &str = "firmware/lighttpd";
const KEPT_SOURCES: &str = "firmware/sources.sha256";
const KEPT_LICENCES: &str = "firmware/LICENSES.txt";

fn main() -> ExitCode {
    let done = match std::env::args().nth(1).as_deref() {
        None => stage(),
        Some("check") => check(),
        Some("sources") => sources_kept(),
        Some(other) => Err(format!("{other}: nothing this program does (check, sources, or neither)")),
    };
    match done {
        Ok(done) => {
            println!("ok {done}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("NOT OK {error}");
            ExitCode::FAILURE
        }
    }
}

fn here(name: &str) -> PathBuf {
    Path::new(HERE).join(name)
}

fn read(path: &Path) -> Result<Vec<u8>, String> {
    std::fs::read(path).map_err(|error| format!("{}: {error}", path.display()))
}

fn text(path: &Path) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|error| format!("{}: {error}", path.display()))
}

fn write(name: &str, content: &[u8]) -> Result<(), String> {
    let path = here(name);
    std::fs::write(&path, content).map_err(|error| format!("{}: {error}", path.display()))
}

fn stage() -> Result<String, String> {
    let packages = linked()?;
    let program = built(&packages)?;
    write(KEPT, &program)?;
    write(KEPT_SOURCES, format!("{}\n", sources()?).as_bytes())?;
    write(KEPT_LICENCES, licences(&packages)?.as_bytes())?;
    Ok(format!("{KEPT} is written, {} bytes, SHA-256 {}", program.len(), sha256(&program)))
}

fn check() -> Result<String, String> {
    let (program, kept) = (built(&linked()?)?, read(&here(KEPT))?);
    if program != kept {
        return Err(format!("a build has the SHA-256 {}, {KEPT} {}", sha256(&program), sha256(&kept)));
    }
    Ok(format!("{KEPT} is what the sources build here, {} bytes, SHA-256 {}", kept.len(), sha256(&kept)))
}

fn sources_kept() -> Result<String, String> {
    let again = "`cargo run -p bmc-web --example bmc-web-stage` writes it again";
    let (now, then) = (sources()?, text(&here(KEPT_SOURCES))?);
    if now != then.trim_end() {
        return Err(format!(
            "{KEPT} was built from other sources than these: {again}, and ../src/patch.rs takes its new SHA-256"
        ));
    }
    if licences(&linked()?)? != text(&here(KEPT_LICENCES))? {
        return Err(format!("{KEPT_LICENCES} isn't of the packages the server is built with: {again}"));
    }
    Ok(format!("{KEPT} was built from these sources, and {KEPT_LICENCES} has their licences"))
}

/// What cargo, of the Rust the server is built by, says to `args`.
fn cargo(args: &[&str]) -> Result<Vec<u8>, String> {
    let mut command = Command::new("rustup");
    command.args(["run", RUST, "cargo"]).args(args).current_dir(HERE);
    said(&mut command)
}

fn said(command: &mut Command) -> Result<Vec<u8>, String> {
    let output = command.output().map_err(|error| format!("rustup doesn't run: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "cargo doesn't do it (README.md, \"Building it\", says what it needs):\n{}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    Ok(output.stdout)
}

/// A package linked into the server, but this crate itself.
struct Linked {
    /// `ring 0.17.14`.
    name: String,
    licence: String,
    folder: PathBuf,
}

/// Every package linked into the server, in the order of their names.
fn linked() -> Result<Vec<Linked>, String> {
    let tree = ["tree", "--locked", "-p", "bmc-web", "-e", "normal", "--target", TARGET, "--prefix", "none"];
    let tree = String::from_utf8(cargo(&tree)?).map_err(|error| error.to_string())?;
    let names: BTreeSet<String> = names(&tree);
    let all = cargo(&["metadata", "--locked", "--format-version", "1", "--filter-platform", TARGET])?;
    let all: Value = serde_json::from_slice(&all).map_err(|error| error.to_string())?;
    let all = all["packages"].as_array().ok_or("cargo metadata names no packages")?;
    let mut linked = Vec::new();
    for package in all {
        let its = |name: &str| package[name].as_str().ok_or_else(|| format!("a package without its {name}"));
        let name = format!("{} {}", its("name")?, its("version")?);
        if names.contains(&name) {
            let folder = Path::new(its("manifest_path")?).parent().ok_or("a manifest in no folder")?.to_path_buf();
            linked.push(Linked { name, licence: its("license")?.to_string(), folder });
        }
    }
    linked.sort_by(|a, b| a.name.cmp(&b.name));
    if linked.len() != names.len() || linked.is_empty() {
        return Err(format!("cargo tree has {} packages, cargo metadata {} of them", names.len(), linked.len()));
    }
    Ok(linked)
}

/// The packages in what `cargo tree --prefix none` says, `ring v0.17.14` and perhaps more on the line, as
/// `ring 0.17.14`; but for this crate, the only one of a folder.
fn names(tree: &str) -> BTreeSet<String> {
    let package = |line: &str| {
        let mut words = line.split(' ');
        let (name, version) = (words.next()?, words.next()?);
        (name != "bmc-web").then(|| format!("{name} {}", version.trim_start_matches('v')))
    };
    tree.lines().filter_map(package).collect()
}

fn built(packages: &[Linked]) -> Result<Vec<u8>, String> {
    // A folder of its own, as the cargo that runs this may be building in the workspace's.
    let folder = here("../target/bmc-web");
    // Where the sources lie on this computer is in no build of them: a panic says its place by these names.
    let mut flags = vec![FLAGS.to_string()];
    flags.extend(packages.iter().map(|package| {
        format!("--remap-path-prefix={}=/{}", package.folder.display(), package.name.replace(' ', "-"))
    }));
    flags.push(format!("--remap-path-prefix={HERE}=/bmc-web"));
    let mut command = Command::new("rustup");
    command
        .args(["run", RUST, "cargo", "build", "--locked", "--profile", PROFILE, "--target", TARGET])
        .args(["-p", "bmc-web", "--example", "bmc-web", "--target-dir"])
        .arg(&folder)
        .current_dir(HERE)
        .env_remove("RUSTFLAGS")
        .env("CARGO_ENCODED_RUSTFLAGS", flags.join("\u{1f}"));
    // The C in ring, for ARMv5, which Apple's clang doesn't know: Homebrew's does.
    let homebrew = Path::new("/opt/homebrew/opt/llvm/bin");
    for (variable, tool) in [("CC", "clang"), ("AR", "llvm-ar")] {
        let variable = format!("{variable}_{}", TARGET.replace('-', "_"));
        if std::env::var_os(&variable).is_none() {
            let tool = if cfg!(target_os = "macos") { homebrew.join(tool) } else { tool.into() };
            command.env(variable, tool);
        }
    }
    said(&mut command)?;
    let program = read(&folder.join(TARGET).join(PROFILE).join("examples/bmc-web"))?;
    // rustls names its versions in what it says of them: a word of 1.2's own handshake is there only if that is built in.
    if program.windows(13).any(|window| window == b"master secret") {
        return Err("TLS 1.2 is built into the server: a package here asks for rustls's feature tls12".to_string());
    }
    Ok(program)
}

/// The licences of `packages`: of each, the texts it comes with, without Apache's where it leaves a choice.
fn licences(packages: &[Linked]) -> Result<String, String> {
    let mut all = String::from(
        "firmware/lighttpd is this repository's own program, under its MIT licence. Built into it are these packages, each\n\
         with the licence it comes with (written by examples/bmc-web-stage.rs), and Rust's standard library, LLVM's\n\
         libunwind and musl, whose licences are in LICENSES-rust.txt.\n",
    );
    for Linked { name, licence, folder } in packages {
        let mut files: Vec<String> = Vec::new();
        for entry in std::fs::read_dir(folder).map_err(|error| format!("{}: {error}", folder.display()))? {
            let file = entry.map_err(|error| error.to_string())?.file_name().to_string_lossy().into_owned();
            if file.starts_with("LICENSE") {
                files.push(file);
            }
        }
        files.sort();
        if files.len() > 1 && licence.contains(" OR ") {
            files.retain(|file| !file.contains("APACHE"));
        }
        if files.is_empty() {
            return Err(format!("{name} comes with no licence"));
        }
        all += &format!("\n\n======== {name}: {licence}\n");
        for file in files {
            all += &format!("\n---- {file}\n\n{}\n", text(&folder.join(&file))?.trim_end());
        }
    }
    Ok(all)
}

/// The SHA-256 of all that makes the program what it is, but for the C compiler.
fn sources() -> Result<String, String> {
    let mut context = Context::new(&SHA256);
    let mut add = |name: &str, content: &[u8]| {
        for part in [name.as_bytes(), content] {
            context.update(&(part.len() as u64).to_le_bytes());
            context.update(part);
        }
    };
    add("how", format!("{RUST} {TARGET} {FLAGS}").as_bytes());
    let workspace = here("..");
    add("profile", section(&text(&workspace.join("Cargo.toml"))?, &format!("[profile.{PROFILE}]"))?.as_bytes());
    add("packages", packages(&text(&workspace.join("Cargo.lock"))?, "bmc-web")?.as_bytes());
    for section_of in ["[package]", "[dependencies]"] {
        add(section_of, section(&text(&here("Cargo.toml"))?, section_of)?.as_bytes());
    }
    add("bmc-web.rs", &read(&here("examples/bmc-web.rs"))?);
    let folder = std::fs::read_dir(here("src")).map_err(|error| error.to_string())?;
    let files = folder.map(|entry| entry.map(|entry| entry.path())).collect::<Result<BTreeSet<_>, _>>();
    for path in files.map_err(|error| error.to_string())? {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        add(&name, &read(&path)?);
    }
    Ok(hex(context.finish().as_ref()))
}

/// `heading`'s lines in a TOML file, up to the next one's, without the comments.
fn section(toml: &str, heading: &str) -> Result<String, String> {
    let mut lines = toml.lines().skip_while(|line| *line != heading);
    let first = lines.next().ok_or_else(|| format!("no {heading}"))?;
    let rest = lines.take_while(|line| !line.starts_with('['));
    let rest = rest.filter(|line| !line.is_empty() && !line.starts_with('#'));
    Ok(std::iter::once(first).chain(rest).collect::<Vec<_>>().join("\n"))
}

/// A package as Cargo.lock has it.
struct Package<'a> {
    version: &'a str,
    checksum: &'a str,
    needs: Vec<&'a str>,
}

/// `name`'s value among `lines`, or nothing: a package of this workspace has no checksum.
fn value<'a>(lines: &'a str, name: &str) -> &'a str {
    let its = |line: &'a str| line.strip_prefix(name)?.strip_prefix(" = \"")?.strip_suffix('"');
    lines.lines().find_map(its).unwrap_or("")
}

/// `of` and every package it is built with, straight or by another: name, version, checksum.
fn packages(lock: &str, of: &str) -> Result<String, String> {
    let mut all: BTreeMap<&str, Vec<Package>> = BTreeMap::new();
    for package in lock.split("[[package]]").skip(1) {
        // Each on a line of its own, ` "name",` or, where there are two of a name, ` "name version",`.
        let needs = package.lines().filter_map(|line| line.strip_prefix(" \"")?.strip_suffix("\",")).collect();
        let (version, checksum) = (value(package, "version"), value(package, "checksum"));
        all.entry(value(package, "name")).or_default().push(Package { version, checksum, needs });
    }
    let (mut wanted, mut seen) = (vec![of], BTreeSet::new());
    while let Some(want) = wanted.pop() {
        let (name, version) = want.split_once(' ').unwrap_or((want, ""));
        let found = all.get(name).ok_or_else(|| format!("Cargo.lock has no {want}"))?;
        for package in found.iter().filter(|package| version.is_empty() || package.version == version) {
            if seen.insert(format!("{name} {} {}", package.version, package.checksum)) {
                wanted.extend(&package.needs);
            }
        }
    }
    Ok(seen.into_iter().collect::<Vec<_>>().join("\n"))
}

fn sha256(bytes: &[u8]) -> String {
    hex(ring::digest::digest(&SHA256, bytes).as_ref())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_section_ends_at_the_next() {
        let toml = "[a]\nx = 1\n\n# for b\n[profile.b]\ny = 2\n# why\nz = 3\n\n[c]\nw = 4\n";
        assert_eq!(section(toml, "[profile.b]").unwrap(), "[profile.b]\ny = 2\nz = 3");
        assert_eq!(section(toml, "[c]").unwrap(), "[c]\nw = 4");
        assert!(section(toml, "[d]").is_err());
    }

    #[test]
    fn a_program_s_packages_are_all_it_is_built_with_and_no_others() {
        let lock = r#"version = 4

[[package]]
name = "ours"
version = "0.1.0"
dependencies = [
 "a",
 "b 2.0.0",
]

[[package]]
name = "a"
version = "1.0.0"
source = "registry"
checksum = "aa"
dependencies = [
 "ours",
]

[[package]]
name = "b"
version = "1.0.0"
checksum = "b1"

[[package]]
name = "b"
version = "2.0.0"
checksum = "b2"

[[package]]
name = "another"
version = "1.0.0"
"#;
        assert_eq!(packages(lock, "ours").unwrap(), "a 1.0.0 aa\nb 2.0.0 b2\nours 0.1.0 ");
        assert!(packages(&lock.replace("\"b 2.0.0\"", "\"c\""), "ours").is_err());
    }

    #[test]
    fn a_tree_s_packages_are_named_once_and_this_crate_never() {
        let tree = "bmc-web v0.1.0 (/some/where)\nlibc v0.2.1\nring v0.17.14\ncfg-if v1.0.5\nring v0.17.14 (*)\n\n";
        assert_eq!(names(tree).into_iter().collect::<Vec<_>>(), ["cfg-if 1.0.5", "libc 0.2.1", "ring 0.17.14"]);
    }
}
