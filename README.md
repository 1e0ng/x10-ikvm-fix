# x10-ikvm-fix

A fix for the HTML5 iKVM console of Supermicro X10 boards whose BMC runs ATEN's firmware 3.90:

- **Any keyboard layout types right.** The console now sends each key by its place on the keyboard, so the server's
  own layout alone decides what it types, as with a keyboard plugged into the server. Dvorak, AZERTY, QWERTZ and the
  rest stop coming out garbled.
- **The picture fits the window.** It starts at the window's left edge, with no blank band on the left and nothing cut
  off on the right, and it keeps the scale you chose when the server changes resolution.
- **It works on a phone.** On a phone or a tablet, held upright or on its side, you see the server's whole screen, as
  large as the window can show it. A tap lands on the pixel under your finger, and the menu and the virtual keyboard
  each have a button beside the picture. On a desktop, the console looks as it did.
- **No dialog in the way.** The console no longer opens a dialog each time it loads to say that your browser can't
  record video.
- **An update no longer crashes the BMC.** 3.90's own update erases the system that the BMC is running from, and can
  kill it half-way. Once a BMC runs this firmware, its update first locks that whole system in memory, or refuses and
  erases nothing. That goes for every update, one from the BMC's own web page too.
- **A web server of today.** 3.90 serves its pages with lighttpd of 2012, which speaks TLS 1.2 and nothing newer. This
  firmware has [a small one of our own](webserver) in its place, which speaks TLS 1.3 alone. A browser or a tool with
  nothing newer than TLS 1.2 can't connect to it. If you need one, [stay with version 0.3.0](#use).

The tool patches your own copy of Supermicro's firmware. It can show you the patched console in front of your real BMC
before anything is flashed, and then flash it the way the BMC's own Firmware Update page does. It is written in Rust.

> **Don't flash with a version before 0.2.2.** Versions 0.1.0 and 0.2.0 can crash the BMC in the middle of its own
> update. On 23 Dec 2026 a build with the same fault did, and that BMC was dead until its boot loader was given a whole
> firmware the next day ([the way back](#risks-and-the-way-back)). Version 0.2.1 only made this less likely. The fault
> is in 3.90's own update, and it shows when the BMC is short of memory, as it can be once its remote console has been
> used ([why](#why-an-update-could-kill-the-bmc)). So this tool restarts the BMC before the update, since version 0.2.2,
> and puts a mended update into the firmware, since version 0.3.0. The preview needs no flash and carries none of this
> risk. See [What was tested](#what-was-tested-and-how).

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

**Phones.** The page shows the picture at the scale set in Preference, 100 % at first, however small the window is. A
phone's window is about 400 pixels wide, so it held only a part of the server's screen.

**The dialog.** The console can record video only in Chrome. In any other browser, it opened a dialog saying so each
time it loaded.

**The web server.** lighttpd 1.4.32 speaks no TLS 1.3. It also keeps the whole of an uploaded firmware in the BMC's
memory before it hands it on: 32 MB of the 79 MB that the BMC's Linux has.

**The update.** It could kill the BMC half-way. This one needs a section of its own.

## Why an update could kill the BMC

The BMC is a small Linux computer with 79 MB of memory, on the X10DRG-Q. It runs from two compressed filesystems in its
flash chip. Like any Linux, it keeps only the parts of a program that it needs right now, and reads the rest from the
flash again when it wants them. When memory runs short, it throws program code out, because it can always be read again.

Then 3.90's update erases both filesystems, block by block, while the BMC is still running from them. From that moment
on, code that isn't in memory is gone for good. The next program that needs such a piece crashes. When that program is
init, the first one, the kernel stops too: "Attempted to kill init!". The BMC is dead, its flash half erased.

What makes memory short is ordinary use. Taking a picture of the server's screen costs the BMC up to 17.6 MB for a
moment, and leaves its web server up to 6.3 MB larger. Then the update's own upload takes 32 MB.

So the mended update holds the whole running system in memory first. The BMC's updates all go through one function,
`process_image` in `/lib/libipmi.so`: those of the web page, of IPMI, of Redfish and of the BMC's own command line.
Before its first erase, it now does this:

1. It keeps Linux from ending the updater if memory runs out.
2. It empties the file cache and counts the free memory. Both filesystems take 22.7 MB, and 4 MB must be left.
3. It reads both filesystems into memory, locks them there, and checks that every page is there.
4. Only then does it erase. Nothing the BMC may want is read from the flash any more, whatever was thrown out before.

If any of this fails, nothing is erased. The update's progress reads 255, and the BMC restarts by itself onto what it
ran before. That also frees its memory, so the next try has more of it. The one thing this can't help is a power cut in
the middle: the flash is then half erased, as before.

A BMC has the mended update only once it runs this firmware. The flash that puts it there is still 3.90's own. For that
one, `x10-ikvm-fix flash` restarts the BMC first, because a BMC that has just started has all its code in memory and
keeps it there.

## What it changes

Five files of the BMC's web filesystem, each as a unified diff in [patches/](patches):

| File | Change |
|---|---|
| [`novnc/include/keyboard.js`](patches/novnc/include/keyboard.js.diff) | A table from each key's place, `KeyboardEvent.code`, to the keysym of the US key there, unshifted. The BMC's own keymap turns that keysym into the key's USB HID usage. |
| [`novnc/include/input.js`](patches/novnc/include/input.js.diff) | Keys the table knows are sent by position on keydown and keyup, and their keypress is swallowed. Held keys are let go when the window loses focus, and modifiers are no longer re-sent from mouse events. On a Mac, Caps Lock and keys pressed with Command are pressed and released at once, because macOS reports them differently. Keys with no position (a phone's keyboard, the page's virtual keyboard) still go by character. On a phone, a finger's place on the server's screen is worked out from the picture as it is shown, and a finger that slides off the picture stays at its edge. |
| [`novnc/include/display.js`](patches/novnc/include/display.js.diff) | The picture keeps the scale you chose when the server changes resolution. On a phone, the server's whole screen is fitted to the window instead, and fitted again when the server changes resolution, when you turn the phone, and when the browser's bars come or go. |
| [`page/man_ikvm_html5_bootstrap.www`](patches/page/man_ikvm_html5_bootstrap.www.diff) | The iKVM page loses the console's `container` and `jumbotron`, so the picture starts at the window's left edge. On a phone, the picture has the whole window, with a button for the menu and one for the virtual keyboard beside it. The dialog about recording goes into a `<template>`, whose contents a browser keeps out of the page, so the console finds no dialog to open. |
| [`page/main_fw_upgrade.www`](patches/page/main_fw_upgrade.www.diff) | The update's progress page says so when an update was refused and nothing was written. 3.90's page takes any number from 100 up, and so 255 too, for an update that is done. |

"On a phone" here means wherever the browser says that a finger is the main pointer (`pointer: coarse`), so a tablet
counts too. Preference hides its scale setting there, because the picture always fits the window. None of this applies
on a desktop.

To go back to typing by character in a browser, run `localStorage.setItem('kbd_positional', 'off')` in its console
and reload the page.

And two files of its root filesystem. The library that every update goes through, `/lib/libipmi.so`, changes in three
places:

- The call that begins the first erase goes to new code instead.
- That code, 1,232 bytes, is in what was empty space after the library's own code.
- The file's header says how long its code is now.

The new code is written in Rust, with its tests, in [hold/](hold). What it builds is kept as `hold/code.arm`, and a test
builds it again and compares the two, byte for byte.

The web server, `/usr/local/httpd/sbin/lighttpd`, is replaced whole by our own, which keeps the name. It is written in
Rust, in [webserver/](webserver). It reads the BMC's own configuration and runs the BMC's own programs, so its pages,
its Redfish and its console stay as they were. [Its README](webserver/README.md) lists every difference from lighttpd.

**None of Supermicro's or ATEN's files are in this repository.** The diffs hold our own lines, plus a line of the
vendor's text around each change to say where it goes. Even the dialog is left out: the diff adds the `<template>`'s two
lines around it. The tool takes the files it changes from the image you downloaded. It changes a file only if its
SHA-256 is 3.90's, and accepts the result only if its SHA-256 is the one the change was made to give. The test
`tests/real_image.rs` checks every file in this repository, but for licences and our web server as built, against the
vendor's whole web filesystem and the scripts and settings of its root filesystem. No run of text with words in it is
longer than the longest single line a diff carries, which is 80 bytes.

[patches/0.1.0/](patches/0.1.0) keeps the diffs as version 0.1.0 of this tool had them, where they have changed since.
`preview` uses them to recognise that version's files on a BMC flashed with its image, and the tests use them to check
that a desktop's console still looks the same.

## Use

You need Rust 1.87 or later, and Supermicro's zip. Download the zip from Supermicro's page for your board's BMC
firmware, or directly from
<https://www.supermicro.com/Bios/softfiles/12115/REDFISH_X10_390_20200717_unsigned.zip>. Supermicro's site may refuse
command-line downloads, so use a browser if it does. Supermicro publishes this image for many X10 boards with an
ASPEED AST2400 BMC. Make sure their page for your board lists this exact file.

```
cargo install --git https://github.com/1e0ng/x10-ikvm-fix --locked
```

Version 0.3.0 has all the fixes but keeps lighttpd, for browsers and tools with nothing newer than TLS 1.2:

```
cargo install --git https://github.com/1e0ng/x10-ikvm-fix --tag v0.3.0 --locked
```

1. **Check** the zip. This reads it whole, checks every CRC-32, proves that repacking it with no change gives the same
   bytes, and checks that the patch applies. It sends nothing anywhere.

   ```
   x10-ikvm-fix check REDFISH_X10_390_20200717_unsigned.zip
   ```

2. **Build** the patched image. The command writes `REDFISH_X10_390_20200717_ikvm-fix.bin` and a report that lists
   every byte range that differs from Supermicro's image, all of them inside the two filesystems' partitions and their
   index entries. The image's SHA-256 should be
   `e085ef7caa5d60267e8d06535292c295508b55f289b77a4bb2cc661157f94c8e`.

   ```
   x10-ikvm-fix build REDFISH_X10_390_20200717_unsigned.zip --out out
   ```

   If your BMC runs an earlier version's image, build and flash this one the same way. Their SHA-256s:

   | Version | Image |
   |---|---|
   | 0.1.0 | `ef929299df14369ddfa72100ca52c2f9a6d1b05b39d6c785e4e66894b6a2b5ae` |
   | 0.2.0 to 0.2.2 | `1329747cfa984f6501ef65dd3fdbdeac60ef7ab7148abcea78007fec5cad3379` |
   | 0.3.0 | `9471960d48830cbe8b791d102c18ce4aa4d025101330cc2152b8ccd00cc7c6ac` |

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
   BMC's file is 3.90's, or the one an earlier version of this tool put there. Open that address, sign in as usual, and
   choose Remote Control, then iKVM/HTML5. The proxy keeps no login, logs only paths and statuses, and stops after
   `--for` (8 hours at most).

   ```
   x10-ikvm-fix preview --firmware REDFISH_X10_390_20200717_unsigned.zip --bmc https://192.0.2.10 --cert-sha256 <SHA-256>
   ```

   The proxy speaks plain HTTP. Give it another `--listen` address only on a network you trust. To try the console on
   a phone, add `--listen` with this computer's own address, such as `--listen 192.0.2.20:8080`, and open that address
   on the phone.

5. **Do a dry run of the flash.** It checks the image, signs in, reads what the BMC runs, signs out, and lists each
   step `--write` would take. Nothing is written. The password comes from `BMC_PASSWORD`, or the tool asks for it.

   ```
   x10-ikvm-fix flash --image out/REDFISH_X10_390_20200717_ikvm-fix.bin --bmc https://192.0.2.10 --user ADMIN --cert-sha256 <SHA-256>
   ```

6. **Flash** by adding `--write`, once you have read [the risks](#risks-and-the-way-back): a flash can leave the BMC
   dead, and the preview gives you the same console without one. The tool first restarts the BMC, so that the update
   finds it with enough memory. It stops there, with nothing written, unless the BMC really has restarted: it must go
   away, come back, and no longer know the session from before. Then the tool takes the same steps as Maintenance >
   Firmware Update in the BMC's web interface, with Preserve Configuration, Preserve SDR and Preserve SSL all kept. It
   waits for the BMC to restart once more and checks it: the Redfish version, the same login, the patched page and
   scripts, and the same certificate.

   Leave the BMC alone while this runs. Close its web interface in every browser, and stop any monitoring that asks it
   for something. Its System page can capture the server's screen by itself as it opens, and that takes the memory the
   update needs.

   A BMC that already runs this version's firmware may refuse the update, because it can't hold its system in memory.
   The tool then says that the progress reads 255. Nothing is erased, and the BMC restarts by itself. Once it is back,
   flash again.

## What was tested, and how

**Version 0.1.0**, which fixed the keys and the picture on a desktop, was tested on one machine: a Supermicro
SYS-7048GR-TR with an X10DRG-Q board, whose BMC ran 3.90, with Windows Server on the host.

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
  both. The patch is now carried as diffs instead of whole files. The image that version 0.1.0 builds differs from the
  one flashed only in four comment lines that named where the code came from. Given those lines as first written,
  version 0.1.0 rebuilds the flashed image byte for byte, SHA-256
  `c2944d9a921a6ea3d9a88f8f543290cd15b51cb4b2b4348728bf72e5e11f57c8`.
- **What is new here and only partly tested on hardware.** The TLS handling is new: certificate pinning, where the
  private tool accepted any certificate. It is tested against a local TLS server, and against the real BMC for
  reading, pinning and refusing certificates. The flash is the same flow, ported. It is tested against a stand-in BMC
  that implements the update's pages and CGIs as 3.90's web filesystem has them, but it has not run on hardware in this
  form.
- **Not tested:** other X10 boards, desktop browsers other than Safari on macOS, and layouts other than Dvorak. The
  mechanism doesn't depend on the layout.

**Version 0.2.0** adds the phone's console and removes the dialog. On 23 Dec 2026 it was tested in a browser, with
no BMC: 3.90's own page and scripts, patched from Supermicro's zip, ran in headless Chrome 159 on a Mac. A stand-in for
the BMC sent a test picture in the BMC's own video coding.

- **On a phone**, which Chrome emulated by its size and its touch, the whole picture was in the window, upright and on
  its side, at six resolutions from 720 x 400 to 1920 x 1200. Taps near two opposite corners of the picture reached the
  stand-in within a pixel of where they were aimed. The menu, Ctrl+Alt+Del, the power control, Preference and the
  virtual keyboard all worked by touch.
- **The dialog** opened in version 0.1.0's console when the browser said it was Safari. It didn't in this version's.
- **On a desktop**, five screenshots of this version's console were the same as version 0.1.0's, pixel for pixel.

**On the real BMC, 23 Dec 2026.** Both of these used the private tool that this repository was extracted from, with an
earlier build of version 0.2.0's console, on the BMC that version 0.1.0 was tested on:

- **The preview worked.** Through the preview proxy, the console was opened on a phone and looked right. It still showed
  the dialog. The build without the dialog wasn't looked at on a phone before the flash.
- **The flash failed, and that BMC didn't start again** until its boot loader was given a whole firmware the next day
  ([the way back](#risks-and-the-way-back), step 3). What happened was read before that from its memory and its flash
  chip, from the host, and then made to happen again in an emulator:
  - The BMC had run short of memory, because its remote console had been used. In the hour and a half before the update,
    the server's screen had been captured 50 times through the BMC's web interface. Each capture takes memory twice: the
    console's server held up to 17.6 MB of the 79 MB that the BMC's Linux has, and the web server grew by 6.3 MB for the
    largest picture and kept that. To make room for this and for the 32 MB upload, the kernel had thrown program code
    out of memory. That is harmless as a rule, because the code is read again from the flash chip when it is needed.
  - The BMC had also been up for 8.6 days, but that had nothing to do with it: none of its other programs had grown.
  - The update erases the root filesystem block by block, while the web server and init still run from it. Once its
    block is erased, code that isn't in memory can't be read any more.
  - The tool waited 60 s for an answer to the flash's start, which never came, and then opened the progress page on a
    new HTTPS connection. The web server needed TLS code that had been thrown out and was erased by then, and died.
    That woke init, which needed erased code too, and the kernel stopped: "Attempted to kill init!".
  - Nothing of the new image had been written, so the image didn't cause this. The boot loader is whole.
- **The flash of 14 Dec 2026 ran the same risk.** Its start wasn't answered within 60 s either, and no progress was
  read. It seems to have got through by luck.

**In an emulator, 23 Dec 2026.** QEMU's `supermicrox11-bmc` machine ran a copy of that BMC's flash chip, with what the
failed update had erased filled in again. Each run flashed a fresh copy. "Whole" means that every block was written, the
BMC came back, and every check of the tool passed.

In the first runs, memory was short only before the update, while the screen was captured, as it was that night. The
emulator has no video to capture, so the kernel was made to keep some memory free in place of what the real console
took:

| Version | Captures | Memory kept free meanwhile | Result |
|---|---|---|---|
| 0.2.0, waits 60 s | none, or 2 | none | whole |
| 0.2.0, waits 60 s | 12, or 51 | 16 to 22 MB | the web server died in 4 of 8 runs; the other 4 were whole |
| 0.2.2, restarts the BMC first | 2 | none | whole |
| 0.2.2, restarts the BMC first | 12 | 20 MB | whole |

In the other runs, memory was short by a given amount all through the update:

| Memory short by | 0.2.0 waits 60 s | 0.2.1 goes on after 1 s | 0.2.2 restarts the BMC first |
|---|---|---|---|
| nothing, just started | whole | | |
| 10 MB | crashed | written, but init lost code | whole |
| 11 MB | crashed | written, but init lost code | whole |
| 12 MB | crashed | whole | whole |
| 13 MB and more | out of memory in the upload, nothing written | | whole, 14 MB short |

"Crashed" is the real BMC's own end, "Attempted to kill init!", with nothing of the new image written. Version 0.2.2
made its two rows in the first table, and the runs at 10, 11 and 12 MB in its column of the second. All the others were
made by the private tool that this repository was extracted from, which took the same steps. A BMC that was restarted
first threw no code out of memory in any of its runs.

**Version 0.2.2** therefore restarts the BMC before the update, as the BMC's own Unit Reset page does. A BMC that has
just started keeps all its code in memory through the upload. The tool does this only once it holds the update's lock,
so it never restarts a BMC that someone else is updating.

**Version 0.3.0** mends the update itself ([why](#why-an-update-could-kill-the-bmc)). It was tested with the private
tool, whose changed library is this version's, byte for byte, as is the whole root filesystem.

In the emulator, on the evening of 23 Dec 2026, a BMC that ran the mended firmware was flashed the way that had killed
the real one: no restart first, and the wait of 60 s.

| Memory | Result, once each |
|---|---|
| nothing short | whole |
| short by 10, 11 and 12 MB all through the update, where 3.90's own had crashed each time | whole, all three |
| 12 captures, 16 and 22 MB kept free until the upload page opened | whole, both |

In none of the six did a read of the flash fail. Told of too little free memory, the update refused in all three runs:
the progress read 255, nothing was erased, and the BMC restarted by itself. A BMC with version 0.1.0's console, on
3.90's own update, took the mended firmware the way this tool gives it, restarted first; and then took it once more.

**On the real board, 24 Dec 2026.** That morning the BMC whose update had crashed got this version's root filesystem,
byte for byte, through its boot loader. In the afternoon its own mended update ran for the first time, driven by the
private tool with the steps that this tool takes. The BMC was restarted first, the upload took 60 s, and the new
firmware was written whole in 385 s. The BMC answered again 68 s after it went away, with its settings, its login and
its certificate kept. The console showed the server's screen, and the server kept running throughout. That is one update
on one board, and what it wrote was the private build that version 0.4.0 comes from. Version 0.3.0's own image hasn't
been flashed onto a real board.

**Version 0.4.0** puts our own web server in lighttpd's place. [Its README](webserver/README.md#what-was-tested-and-how)
says how the two were compared in an emulator, by 940 requests.

- **On the real board.** The update of 24 Dec 2026 just described wrote it there, in the private build. That build's web
  server is this version's code, and nothing else in its root filesystem differs. Its pages differ in comments, in one
  name, and in how the recording dialog is left out. Since that afternoon the BMC serves its pages, its Redfish and its
  remote console with it, over TLS 1.3, and refuses TLS 1.2.
- **In the emulator**, on the same day, this version's own image was flashed with this tool onto a copy of that BMC's
  chip: first over 3.90's own update and web server, then once more over this version's. Version 0.3.0's tool also put
  version 0.3.0's image back over this version's. Each time the chip then held the image's kernel and both its
  filesystems byte for byte. On a busy Mac the three flashes took 588 s, 505 s and 481 s.
- **Not tried yet:** this version's own image on a real board.

The code is formatted with rustfmt, as `rustfmt.toml` sets it: run `cargo fmt --all` before a commit, and
`cargo fmt --all --check` to check. `.git-blame-ignore-revs` lists the commit that only formatted it, for
`git blame --ignore-revs-file .git-blame-ignore-revs`.

Run the tests with `cargo test --workspace`. They use synthetic images laid out as 3.90's. One of them builds the
BMC's new code again, which needs the Rust it was built with, and its target, once:

```
rustup toolchain install 1.99.1 --profile minimal --target armv5te-unknown-linux-musleabi
```

`tests/phone.rs` runs the patched page in a real browser, as a phone, as a tablet and as a desktop. For that you need
Google Chrome or Chromium. The tests use the program that `CHROME_BIN` names, or else the first they find of
`chrome-headless-shell`, `google-chrome`, `google-chrome-stable`, `chromium`, `chromium-browser` and, on a Mac, Google
Chrome in Applications. If there is none, they fail and say what to install.

What the browser runs there is the diffs in `patches/`, applied to stand-ins for the vendor's files. Each stand-in, in
[tests/fixtures/](tests/fixtures), is our own text around the few lines that the diffs carry.

With Supermicro's zip, you can also run the tests on the real image, and on 3.90's own page and scripts with a
stand-in for the BMC. The second command leaves its screenshots in `target/tmp/phone`:

```
BMC_FIRMWARE_ZIP=REDFISH_X10_390_20200717_unsigned.zip cargo test --test real_image -- --ignored --nocapture
BMC_FIRMWARE_ZIP=REDFISH_X10_390_20200717_unsigned.zip cargo test --test phone -- --ignored --nocapture
```

`tests/preview.rs` has one more test, `the_real_bmc_through_the_preview`, for a BMC that runs 3.90, stock or patched by
an earlier version of this tool. It takes `BMC_URL`, `BMC_USER`, `BMC_PASSWORD`, `BMC_FIRMWARE_ZIP` and, optionally,
`BMC_CERT_SHA256`.

CI, in [`.github/workflows/ci.yml`](.github/workflows/ci.yml), checks every push and pull request on GitHub's Linux
runner, which comes with Google Chrome: `cargo fmt --all --check`,
`cargo clippy --workspace --all-targets --locked -- -D warnings` and `cargo test --workspace --locked`. The tests that
need Supermicro's zip or a real BMC are ignored there, as they are in a plain `cargo test`.

## How it works

The 32 MiB SPI image has an index at `0x1fc0000`: one `[img]: start length crc32 name` line for each image, each with
zlib's CRC-32. The partitions come from the kernel's own MTD table, which the tool reads from the gzip'd uImage. The
root filesystem is a cramfs at `0x400000`, and the web filesystem one at `0x1700000`, mounted at `/web`. ATEN's footer
follows that one and holds the firmware's version and four hex digits of each filesystem's CRC-32 and length.

The tool rebuilds each cramfs in the same order. Every unchanged file's compressed blocks are copied byte for byte, so
repacking with no change gives the same 33,554,432 bytes. Only the seven files that change are compressed anew. The tool
then rewrites each cramfs's size and CRC-32, moves the footer after the web filesystem, and updates the index's entries.
Finally it reads the new image back, checks it whole, and compares it with the original byte range by byte range.

The key table is checked against the keymap in the image's own `ast2100.js`: each of its 106 keys must come out as its
own USB HID usage. The preview patches the iKVM page as the BMC serves it, with the session's values filled in. It does
so only where the page is 3.90's template with its tags filled in, or that template as an earlier version of this tool
patched it. In that case it undoes the earlier version's diff first.

To port the patch to another firmware, `x10-ikvm-fix check FILE --extract DIR` writes that image's seven originals. Make
the diffs against them with `diff -U1`, then give the new SHA-256s in `src/patch.rs`. The library takes more: the
addresses in `src/library.rs` and `hold/link.ld`, and the few instructions in `hold/examples/bmc-hold.rs` that work with
3.90's own `process_image`, were read off its machine code. The web server stops at any line of lighttpd's configuration
that it doesn't know, so try it on the other firmware's first.

## Risks, and the way back

Flashing a BMC can leave it unusable. You flash at your own risk.

- The update erases the system the BMC is running from. On 23 Dec 2026 that crashed the BMC part-way; the server itself
  kept running. The restart before the update, and then the mended update, remove the cause of that crash. A power cut
  in the middle would still leave the BMC the same way. The way back for such a BMC is step 3 below.
- After the flash, only a browser or a tool that speaks TLS 1.3 reaches the BMC's web interface. IPMI itself, on port
  623, isn't touched, so `ipmitool` works as before. If you find that you need TLS 1.2, flash version 0.3.0's image with
  version 0.3.0 of this tool.
- Supermicro's guide warns that once the BMC enters update mode, the server will reboot even if you cancel the update.
  The X10DRG-Q here kept running through all three of its flashes, but another board may not. Flash when the server may
  restart.
- In update mode the BMC stops its iKVM and other services. If the upload is refused, nothing is written, but only a
  BMC restart (Maintenance > Unit Reset) brings those services back.
- The image is unsigned, as Supermicro's own 3.90 is. An X10DRG-Q took it. A BMC that insists on a signed image refuses
  it at the upload, before anything is written.

**The way back:**

1. If the BMC doesn't come back, wait five more minutes. Then remove the server's power and restore it, as Supermicro
   advises.
2. If the web interface comes back but misbehaves, flash Supermicro's own `REDFISH_X10_390_20200717_unsigned.bin` the
   same way: `x10-ikvm-fix flash --image REDFISH_X10_390_20200717_unsigned.bin --bmc ... --user ... --write`.
3. If the web interface doesn't come back, the update was cut short. Step 1 is needed first: pull the power cords, as a
   restart of the server doesn't restart the BMC. At its start the BMC's boot loader then finds no whole firmware, and
   waits for one at the BMC's KCS interface, which the server itself reaches. Supermicro's AwUpdate (Windows) or
   AlUpdate (Linux) from the same zip, run on the server, gives it one: `AwUpdate.exe -f
   REDFISH_X10_390_20200717_unsigned.bin -i kcs -r y`. The boot loader writes it and restarts the BMC.

   **This worked on the real board on 24 Dec 2026**, on the BMC that had failed the day before. I read the way off the
   code of the boot loader and of AlUpdate, tried it in an emulator, and then did it with a program of my own that sends
   what AlUpdate sends, from Windows Server 2025 through Windows' own IPMI driver. AwUpdate and AlUpdate themselves I
   haven't tried. Sending the 24 MB that get written took 37 minutes, writing them 10. The BMC came back with its
   settings, its login and its certificate as they were. The server itself started without its BMC in about 3 minutes;
   it didn't stall.

   Install the server's pending updates first, so that it doesn't restart in the middle, as mine did. The boot loader
   then keeps what it has got and goes on counting from there, so a tool that begins again at the start fails. Pull the
   power cords again before you begin again.

   If `ipmitool` still reaches the BMC on port 623, the BMC does run, and only its web server doesn't. The same command
   should then do without any cord pulled, as Supermicro's usual way to update a running BMC. I haven't needed this.
4. As a last resort, write 3.90's image back with an SPI programmer on the BMC's flash chip. On the X10DRG-Q that chip
   is a Macronix MX25L25635E.

## Licence, and no warranty

MIT; see [LICENSE](LICENSE). The software is provided "as is", without warranty of any kind. You use it, and flash
what it builds, at your own risk.

The three scripts the diffs change are noVNC files, under MPL 2.0, as the BMC's firmware ships them. The patched copies
are made on your own machine from your own download. The web server as built for the BMC holds other people's open
source, such as rustls, ring and musl; their licences are in [webserver/firmware/](webserver/firmware).

This project is not affiliated with or endorsed by Supermicro or ATEN. Supermicro is a trademark of Super Micro
Computer, Inc.
