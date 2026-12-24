//! `check` and `build`, which read files and write files alone: neither sends anything to a BMC.
//!
//! - **`check`**: Supermicro's zip, or the image in it, read and checked whole, its partitions, the index's images with
//!   their CRC-32s and the web filesystem's files listed, a repack with no change proven the same bytes, and the patch
//!   proven to apply, each diff and the change of a library; with `--served`, the files the BMC serves, saved under a
//!   directory by the paths it serves them at, compared with the image's; with `--extract`, the image's own copies of the
//!   files the patch changes written out, to read them, or to make the patch again for another firmware.
//! - **`build`**: the patched image and its report written to a directory, refused for any firmware but 3.90.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::image::{Footer, Image};
use crate::patch::{self, Firmware};
use crate::served::{self, Verdict};

/// Every file under `dir`, by its path from there with `/` between names, sorted, and its bytes.
pub fn files_under(dir: &Path) -> Result<Vec<(String, Vec<u8>)>> {
    let mut files = Vec::new();
    let mut pending: Vec<PathBuf> = vec![dir.to_path_buf()];
    while let Some(here) = pending.pop() {
        for entry in std::fs::read_dir(&here).with_context(|| format!("reading {}", here.display()))? {
            let path = entry?.path();
            if path.is_dir() {
                pending.push(path);
            } else {
                let relative = path
                    .strip_prefix(dir)?
                    .components()
                    .map(|part| part.as_os_str().to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join("/");
                files.push((relative, std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?));
            }
        }
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(files)
}

/// `check FILE`: what `file` is, against `firmware`, said, and whether all of it is as the patch wants: `(ok, said)`.
/// With `served_dir`, what the BMC serves compared; with `extract`, the image's own copies of the files the patch
/// changes written there.
pub fn check(
    file: &Path,
    served_dir: Option<&Path>,
    extract: Option<&Path>,
    firmware: &Firmware,
) -> Result<(bool, String)> {
    let bytes = std::fs::read(file).with_context(|| format!("reading {}", file.display()))?;
    let loaded = patch::load(&bytes, firmware)?;
    let mut ok = loaded.known;
    let mut said: String = loaded.said.iter().map(|line| format!("{line}\n")).collect();
    let image = match Image::parse(&loaded.image) {
        Ok(image) => image,
        Err(error) => {
            said.push_str(&format!("NOT OK the image doesn't read as 3.90's is laid out: {error:#}\n"));
            return Ok((false, said));
        }
    };
    said.push_str("ok the image reads whole: each image's CRC-32, the uImage's, both cramfs's and the footer checked; the partitions as its kernel's own MTD table gives them:\n");
    for line in image.map() {
        said.push_str(&format!("  {line}\n"));
    }
    said.push_str("the index, each CRC-32 zlib's over its image:\n");
    for entry in &image.index.entries {
        said.push_str(&format!("  {}\n", entry.text()));
    }
    said.push_str(&format!(
        "the footer at {:#x}: ATENs_FW, version {}.{:02x}, root filesystem {}, web filesystem {}\n",
        image.footer_at,
        image.footer.major,
        image.footer.minor,
        Footer::said(&image.footer.rootfs),
        Footer::said(&image.footer.webfs)
    ));
    said.push_str(&format!(
        "the kernel: uImage \"{}\", {} bytes gzip'd, loading at {:#x}\n",
        image.uimage.name, image.uimage.size, image.uimage.load
    ));
    for (name, fs) in [("root", &image.root), ("web", &image.web)] {
        said.push_str(&format!(
            "the {name} filesystem: a cramfs of {:#x} bytes, {} inodes, {} blocks, CRC-32 {:08x}\n",
            fs.bytes.len(),
            fs.files,
            fs.blocks,
            fs.crc
        ));
    }
    match image.rebuild(&Default::default()) {
        Ok((same, _)) if same == loaded.image => {
            said.push_str(&format!("ok a repack with no change is the same {} bytes\n", same.len()))
        }
        Ok(_) => {
            ok = false;
            said.push_str("NOT OK a repack with no change isn't the same bytes\n");
        }
        Err(error) => {
            ok = false;
            said.push_str(&format!("NOT OK no repack: {error:#}\n"));
        }
    }
    match patch::originals(&image, firmware) {
        Ok(lines) => lines.iter().for_each(|line| said.push_str(&format!("{line}\n"))),
        Err(error) => {
            ok = false;
            said.push_str(&format!("NOT OK {error:#}\n"));
        }
    }
    match patch::patched_files(&image, firmware) {
        Ok(files) => said.push_str(&format!(
            "ok each of the patch's {} diffs applies, as does its change of {}, and gives the file the patch gives, by its SHA-256\n",
            files.web.len(),
            files.root.keys().cloned().collect::<Vec<_>>().join(", ")
        )),
        Err(error) => {
            ok = false;
            said.push_str(&format!("NOT OK the patch doesn't apply: {error:#}\n"));
        }
    }
    match patch::key_table(&image, firmware) {
        Ok(line) => said.push_str(&format!("ok {line}\n")),
        Err(error) => {
            ok = false;
            said.push_str(&format!("NOT OK {error:#}\n"));
        }
    }
    let files = image.web.files();
    said.push_str(&format!(
        "the web filesystem's {} files, mounted at /web, with their bytes and SHA-256:\n",
        files.len()
    ));
    for node in files {
        said.push_str(&format!(
            "  {} {} {}\n",
            node.path,
            node.inode.size,
            crate::sha256(&image.web.read(&node.path)?)
        ));
    }
    if let Some(dir) = served_dir {
        let compared = served::compare(&image.web, &files_under(dir)?)?;
        said.push_str(&format!("what the BMC serves, saved in {}, against the image's files:\n", dir.display()));
        for one in &compared {
            ok &= one.verdict != Verdict::Differs;
            said.push_str(&format!("{}\n", one.said()));
        }
    }
    if let Some(dir) = extract {
        let web = firmware.patches.iter().map(|patch| (&image.web, patch.path));
        let root = firmware.changes.iter().map(|change| (&image.root, change.path));
        for (fs, own) in web.chain(root) {
            let path = dir.join(own.trim_start_matches('/'));
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&path, fs.read(own)?).with_context(|| format!("writing {}", path.display()))?;
            said.push_str(&format!("wrote the image's {own} to {}\n", path.display()));
        }
    }
    Ok((ok, said))
}

/// `build FILE --out DIR`: the patched image and its report written to `out`, as `firmware.out_name` and
/// `firmware.report_name`: `(built, said)`. Nothing is written for any firmware but `firmware`, or at any step's failure.
pub fn build(file: &Path, out: &Path, firmware: &Firmware) -> Result<(bool, String)> {
    let bytes = std::fs::read(file).with_context(|| format!("reading {}", file.display()))?;
    let loaded = patch::load(&bytes, firmware)?;
    let mut said: String = loaded.said.iter().map(|line| format!("{line}\n")).collect();
    if !loaded.known {
        said.push_str(&format!(
            "NOT OK nothing built: the patch is for {}, {}, alone\n",
            firmware.name, firmware.bin_name
        ));
        return Ok((false, said));
    }
    let built = match patch::build(&loaded.image, firmware) {
        Ok(built) => built,
        Err(error) => {
            said.push_str(&format!("NOT OK nothing built: {error:#}\n"));
            return Ok((false, said));
        }
    };
    std::fs::create_dir_all(out).with_context(|| format!("making {}", out.display()))?;
    let image_path = out.join(firmware.out_name);
    let report_path = out.join(firmware.report_name);
    std::fs::write(&image_path, &built.image).with_context(|| format!("writing {}", image_path.display()))?;
    std::fs::write(&report_path, &built.report).with_context(|| format!("writing {}", report_path.display()))?;
    said.push_str(&built.summary);
    said.push_str(&format!(
        "wrote {} and its report, every byte range that differs from the original, {}\nNothing was sent to any BMC: `x10-ikvm-fix preview` tries the console first, and `x10-ikvm-fix flash` puts the image on one\n",
        image_path.display(),
        report_path.display()
    ));
    Ok((true, said))
}
