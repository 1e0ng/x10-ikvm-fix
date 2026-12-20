# x10-ikvm-fix

A fix for the HTML5 iKVM console of Supermicro X10 boards whose BMC runs ATEN's firmware 3.90:

- **Any keyboard layout types right.** The console now sends each key by its place on the keyboard, so the server's
  own layout alone decides what it types, as with a keyboard plugged into the server. Dvorak, AZERTY, QWERTZ and the
  rest stop coming out garbled.
- **The picture fits the window.** It starts at the window's left edge, with no blank band on the left and nothing cut
  off on the right, and it keeps the scale you chose when the server changes resolution.

The tool patches your own copy of Supermicro's firmware. It can show you the patched console in front of your real BMC
before anything is flashed, and then flash it the way the BMC's own Firmware Update page does. It is written in Rust.

**Supported firmware: exactly one file.** It is Supermicro's `REDFISH_X10_390_20200717_unsigned.zip`, 27,243,801
bytes, with this SHA-256:

```
a825b7f54fceb272e3b708d3d9670d75dc7b378090780030339030c9349d48a7
```

The image inside it is `REDFISH_X10_390_20200717_unsigned.bin`, 33,554,432 bytes, SHA-256
`d7be0f7abeb66335f9f0087b032c1b21714094a462d564c5a806de154db20f2d`. The tool refuses any other file.

## What was wrong

**Keys.** The console is an adaptation of noVNC 0.5. It sends each *character* you type as the US-keyboard key that
types it. Your computer's layout has already turned the key into a character, and then the server's layout turns that
US key into a character again. With Dvorak on both ends, the key in QWERTY's S position types "o". The console sends
"o" as the US O key, and the server's Dvorak turns that key into "r". Shifted symbols go wrong the same way.

**Picture.** The console's page puts the picture inside Bootstrap's fixed 1170-pixel `container` and a `jumbotron`
with 60 pixels of padding on each side. A 1920-pixel picture therefore starts well to the right of the window's left
edge and runs off its right edge. Each time the server changed resolution, the picture also went back to 100 %,
whatever scale was set.

## What it changes

Four files of the BMC's web filesystem, each as a unified diff in [patches/](patches):

| File | Change |
|---|---|
| [`novnc/include/keyboard.js`](patches/novnc/include/keyboard.js.diff) | A table from each key's place, `KeyboardEvent.code`, to the keysym of the US key there, unshifted. The BMC's own keymap turns that keysym into the key's USB HID usage. |
| [`novnc/include/input.js`](patches/novnc/include/input.js.diff) | Keys the table knows are sent by position on keydown and keyup, and their keypress is swallowed. Held keys are let go when the window loses focus, and modifiers are no longer re-sent from mouse events. On a Mac, Caps Lock and keys pressed with Command are pressed and released at once, because macOS reports them differently. Keys with no position (a phone's keyboard, the page's virtual keyboard) still go by character. |
| [`novnc/include/display.js`](patches/novnc/include/display.js.diff) | The picture keeps the scale you chose when the server changes resolution. |
| [`page/man_ikvm_html5_bootstrap.www`](patches/page/man_ikvm_html5_bootstrap.www.diff) | The iKVM page loses the console's `container` and `jumbotron`, so the picture starts at the window's left edge. |

To go back to typing by character in a browser, run `localStorage.setItem('kbd_positional', 'off')` in its console
and reload the page.

**None of Supermicro's or ATEN's files are in this repository.** The diffs hold our own lines, plus a line of the
vendor's text around each change to say where it goes. The tool takes the four files from the image you downloaded.
It applies each diff only to a file whose SHA-256 is 3.90's, and accepts the result only if its SHA-256 is the one the
diff was made to give. The test `tests/real_image.rs` checks every file in this repository against the vendor's whole
web filesystem. No run of text with words in it is longer than the longest single line a diff carries, which is 80
bytes.

## Use

You need Rust 1.87 or later, and Supermicro's zip. Download the zip from Supermicro's page for your board's BMC
firmware, or directly from
<https://www.supermicro.com/Bios/softfiles/12115/REDFISH_X10_390_20200717_unsigned.zip>. Supermicro's site may refuse
command-line downloads, so use a browser if it does. Supermicro publishes this image for many X10 boards with an
ASPEED AST2400 BMC. Make sure their page for your board lists this exact file.

```
cargo install --git https://github.com/1e0ng/x10-ikvm-fix --locked
```

1. **Check** the zip. This reads it whole, checks every CRC-32, proves that repacking it with no change gives the same
   bytes, and checks that the four diffs apply. It sends nothing anywhere.

   ```
   x10-ikvm-fix check REDFISH_X10_390_20200717_unsigned.zip
   ```

2. **Build** the patched image. The command writes `REDFISH_X10_390_20200717_ikvm-fix.bin` and a report that lists
   every byte range that differs from Supermicro's image, all of them inside the web filesystem's partition and its
   index entry. The image's SHA-256 should be
   `ef929299df14369ddfa72100ca52c2f9a6d1b05b39d6c785e4e66894b6a2b5ae`.

   ```
   x10-ikvm-fix build REDFISH_X10_390_20200717_unsigned.zip --out out
   ```

3. **Trust the BMC's certificate.** The tool sends your password only to a BMC it trusts. That means either a
   certificate your system trusts for the name you use, or one you pin by its SHA-256. BMCs ship with a self-signed
   certificate, so read its fingerprint:

   ```
   x10-ikvm-fix cert --bmc https://192.0.2.10
   ```

   Compare it with the certificate your browser shows for the BMC's page. Then pass it to the commands below as
   `--cert-sha256 <SHA-256>`.

4. **Preview** the console, with nothing flashed. A proxy on `http://127.0.0.1:8080/` forwards everything to the BMC.
   On the way, it serves the patched files, made from your zip, in place of the BMC's own. It does so only where the
   BMC's file is 3.90's. Open that address, sign in as usual, and choose Remote Control, then iKVM/HTML5. The proxy keeps
   no login, logs only paths and statuses, and stops after `--for` (8 hours at most).

   ```
   x10-ikvm-fix preview --firmware REDFISH_X10_390_20200717_unsigned.zip --bmc https://192.0.2.10 --cert-sha256 <SHA-256>
   ```

   The proxy speaks plain HTTP. Give it another `--listen` address only on a network you trust.

5. **Do a dry run of the flash.** It checks the image, signs in, reads what the BMC runs, signs out, and lists each
   step `--write` would take. Nothing is written. The password comes from `BMC_PASSWORD`, or the tool asks for it.

   ```
   x10-ikvm-fix flash --image out/REDFISH_X10_390_20200717_ikvm-fix.bin --bmc https://192.0.2.10 --user ADMIN --cert-sha256 <SHA-256>
   ```

6. **Flash** by adding `--write`. The tool takes the same steps as Maintenance > Firmware Update in the BMC's web
   interface, with Preserve Configuration, Preserve SDR and Preserve SSL all kept. It then waits for the BMC to restart
   and checks it: the Redfish version, the same login, the patched page and scripts, and the same certificate.

## What was tested, and how

All of it on one machine: a Supermicro SYS-7048GR-TR with an X10DRG-Q board, whose BMC ran 3.90, with Windows Server
on the host.

- **The preview, 14 Dec 2026.** Through the preview proxy, against the real BMC, the console was used in Safari on a
  Mac, with Dvorak set on both the Mac and the server. Typed text came out right, and the picture started at the
  window's left edge. An automated test drove the same proxy against the BMC: it signed in, got the patched scripts and
  page, and opened the console's WebSocket, whose first frame was the BMC's RFB greeting. The scale fix was in the
  same build, but nobody checked it separately.
- **The flash, 14 Dec 2026.** The image was flashed through the BMC's web update. The BMC answered again 374 seconds
  after it went away. Then every check passed: Redfish read 3.90, the same login worked, the BMC served the patched
  page and scripts, and it served the same certificate as before. The console was checked by hand again afterwards.
  On 16 Dec 2026 the BMC still served the patched scripts.
- **How this repository's code relates to what ran.** This repository was extracted from the private tool that did
  both. The patch is now carried as diffs instead of whole files. The image built here differs from the one flashed
  only in four comment lines that named where the code came from. Given those lines as first written, this
  repository's code rebuilds the flashed image byte for byte, SHA-256
  `c2944d9a921a6ea3d9a88f8f543290cd15b51cb4b2b4348728bf72e5e11f57c8`.
- **What is new here and only partly tested on hardware.** The TLS handling is new: certificate pinning, where the
  private tool accepted any certificate. It is tested against a local TLS server, and against the real BMC for
  reading, pinning and refusing certificates. The flash is the same flow, ported. It is tested against a stand-in BMC
  that implements the update's pages and CGIs as 3.90's web filesystem has them, but it has not run on hardware in this
  form.
- **Not tested:** other X10 boards, browsers other than Safari on macOS, and layouts other than Dvorak. The mechanism
  doesn't depend on the layout.

The code is formatted with rustfmt, as `rustfmt.toml` sets it: run `cargo fmt --all` before a commit, and
`cargo fmt --all --check` to check. `.git-blame-ignore-revs` lists the commit that only formatted it, for
`git blame --ignore-revs-file .git-blame-ignore-revs`.

Run the tests with `cargo test`; they use synthetic images laid out as 3.90's. To run them on the real image too:

```
BMC_FIRMWARE_ZIP=REDFISH_X10_390_20200717_unsigned.zip cargo test --test real_image -- --ignored --nocapture
```

`tests/preview.rs` has one more test, `the_real_bmc_through_the_preview`, for a BMC that still runs stock 3.90. It
takes `BMC_URL`, `BMC_USER`, `BMC_PASSWORD`, `BMC_FIRMWARE_ZIP` and, optionally, `BMC_CERT_SHA256`.

CI, in [`.github/workflows/ci.yml`](.github/workflows/ci.yml), checks every push and pull request on GitHub's Linux
runner: `cargo fmt --all --check`, `cargo clippy --all-targets --locked -- -D warnings` and `cargo test --locked`. The
three tests that need Supermicro's zip or a real BMC are ignored there, as they are in a plain `cargo test`.

## How it works

The 32 MiB SPI image has an index at `0x1fc0000`: one `[img]: start length crc32 name` line for each image, each with
zlib's CRC-32. The partitions come from the kernel's own MTD table, which the tool reads from the gzip'd uImage. The
web filesystem is a cramfs at `0x1700000`, mounted at `/web`. ATEN's footer follows it and holds the firmware's
version and four hex digits of each filesystem's CRC-32 and length.

The tool rebuilds the cramfs in the same order. Every unchanged file's compressed blocks are copied byte for byte, so
repacking with no change gives the same 33,554,432 bytes. Only the four patched files are compressed anew. The tool
then rewrites the cramfs's size and CRC-32, moves the footer after it, and updates the index's entry. Finally it reads
the new image back, checks it whole, and compares it with the original byte range by byte range.

The key table is checked against the keymap in the image's own `ast2100.js`: each of its 106 keys must come out as its
own USB HID usage. The preview patches the iKVM page as the BMC serves it, with the session's values filled in. It does
so only where the page is 3.90's template with its tags filled in.

To port the patch to another firmware, `x10-ikvm-fix check FILE --extract DIR` writes that image's four originals.
Make the diffs against them with `diff -U1`, then give the new SHA-256s in `src/patch.rs`.

## Risks, and the way back

Flashing a BMC can leave it unusable. You flash at your own risk.

- Supermicro's guide warns that once the BMC enters update mode, the server will reboot even if you cancel the update.
  Flash when the server may restart.
- In update mode the BMC stops its iKVM and other services. If the upload is refused, nothing is written, but only a
  BMC restart (Maintenance > Unit Reset) brings those services back.
- The image is unsigned, as Supermicro's own 3.90 is. An X10DRG-Q took it. A BMC that insists on a signed image refuses
  it at the upload, before anything is written.

**The way back:**

1. If the BMC doesn't come back, wait five more minutes. Then remove the server's power and restore it, as Supermicro
   advises.
2. If the web interface comes back but misbehaves, flash Supermicro's own `REDFISH_X10_390_20200717_unsigned.bin` the
   same way: `x10-ikvm-fix flash --image REDFISH_X10_390_20200717_unsigned.bin --bmc ... --user ... --write`.
3. If the web interface doesn't come back, use Supermicro's AwUpdate (Windows) or AlUpdate (Linux) from the same zip.
   Run it on the server itself, through the BMC's KCS interface: `AwUpdate.exe -f REDFISH_X10_390_20200717_unsigned.bin
   -i kcs -r y`.
4. As a last resort, write 3.90's image back with an SPI programmer on the BMC's flash chip. On the X10DRG-Q that chip
   is a Macronix MX25L25635E.

## Licence, and no warranty

MIT; see [LICENSE](LICENSE). The software is provided "as is", without warranty of any kind. You use it, and flash
what it builds, at your own risk.

The three scripts the diffs change are noVNC files, under MPL 2.0, as the BMC's firmware ships them. The patched copies
are made on your own machine from your own download. This project is not affiliated with or endorsed by Supermicro or
ATEN. Supermicro is a trademark of Super Micro Computer, Inc.
