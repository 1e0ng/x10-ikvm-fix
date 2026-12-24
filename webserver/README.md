# The BMC's web server

ATEN's firmware 3.90 serves its web pages, its Redfish and its remote console with lighttpd 1.4.32 of 2012, which speaks
TLS 1.2 and nothing newer. This is a web server in Rust that takes lighttpd's place inside that firmware. It speaks TLS
1.3 alone. Everything else in the firmware stays as it is: the web pages, the 55 CGI programs, the FastCGI program that
answers Redfish, the console's server, lighttpd's own configuration files and the script that starts it.

It is in the image that `x10-ikvm-fix build` writes, since version 0.4.0, as `/usr/local/httpd/sbin/lighttpd`.

## Building it

[firmware/lighttpd](firmware/lighttpd) is the server built for the BMC: one static file of 1.1 MB for ARMv5, kept in the
repository so that an image is the same bytes wherever it is made. After any change to the server, build it again:

```
cargo run -p bmc-web --example bmc-web-stage
```

Then put its new SHA-256 into [src/patch.rs](../src/patch.rs). `tests/stage.rs` fails as long as the program kept isn't
the one of the sources as they are. `cargo run -p bmc-web --example bmc-web-stage -- check` builds it again and compares
the bytes.

Building it needs Rust 1.99.1 with the BMC's target, and LLVM's clang for the C in ring (`brew install llvm` on a Mac):

```
rustup toolchain install 1.99.1 --profile minimal --target armv5te-unknown-linux-musleabi
```

The file kept was built on a Mac. Another version of clang may give other bytes, and `check` then says that they differ.

[firmware/LICENSES.txt](firmware/LICENSES.txt) and [firmware/LICENSES-rust.txt](firmware/LICENSES-rust.txt) are the
licences of what is built into it.

## How it runs

The firmware's `/etc/init.d/httpd` calls it as it called lighttpd:

- `./sbin/lighttpd -t -f CONFIG` says `Syntax OK` if it can serve that configuration, and what is wrong with it
  otherwise, never with an "OK" in it. It doesn't look at the certificate, which the script makes after this call.
- `./sbin/lighttpd -f CONFIG -m lib/` reads the configuration and `/nv/server.pem`, listens, and returns. It leaves two
  processes, both named `lighttpd`: a small one that only waits, and the server. If the server dies, the small one
  starts it again a second or two later. `killall -9 lighttpd` ends both, whichever it comes to first, and a start right
  after works.
- `-D` stays in the foreground, for a trial.

The server makes its keys for TLS once it is in the background, because it waits there for the kernel's random numbers.
A BMC that has just started may have none yet, and the script would wait with it. In the emulator they were there at
once.

It logs to `/tmp/httpd/lighttpd_error.log`, 32 KB at most and as much again of what came before.

## The configuration

It reads lighttpd's own files: `lighttpd.conf`, and `/nv/lighttpd_port.conf`, which says the ports. The firmware's
script edits that second one with sed: the ports, the redirect's line commented or not, HTTP only, HTTPS only, both. The
BMC's own shell and sed made 14 shapes of it in an emulator, and the tests in [src/ports.rs](src/ports.rs) have the same
edits.

The files are read strictly. A line that this server doesn't know is an error, not a guess.

## Where it differs from lighttpd

On purpose:

1. TLS 1.3 alone. A browser or a tool with nothing newer than 1.2 can't connect.
2. Plain HTTP serves nothing. Every request on the HTTP port gets a 301 to the same address on HTTPS, whatever the
   redirect setting says. With "HTTP only" set, HTTPS is served all the same, on the port the file's commented lines
   name: nobody is locked out, and nothing goes in the clear.
3. A CGI program that ends without printing anything gives an empty 200, always. lighttpd gives a 200 or a 500, by a
   race between the program's end and its output's. One killed by a signal before it printed anything gives a 500.
4. A request's body goes to the program as it arrives. lighttpd keeps all of it in the BMC's memory first.
5. `Expect: 100-continue` is answered, where lighttpd refuses it with a 417. A body in chunks gets a 411 whatever the
   method, where lighttpd takes a GET's chunks for the next request.
6. A file's ETag is of its content, computed once. lighttpd's is of the file's number, size and time, and all times in
   the firmware are 0, so a file changed by an update could keep its ETag. `Last-Modified` isn't sent for such files,
   and `If-Modified-Since` not heeded: a browser would take a file of 1970 as good for years without asking.
7. Requests are read more strictly: a header without a name, a header over two lines, or a line that ends in a bare line
   feed is a 400. WebDAV's methods are a 501. A request's head may have 16 KB and 100 fields.
8. A `Range` that makes no sense gets the whole file, not an empty answer. One with a blank in its list is read. The
   page of a 416 has none of the file before it.
9. A program that doesn't read all of its input answers all the same. lighttpd gives a 500 for a large body it couldn't
   hand over. What a program prints beyond its own Content-Length is dropped, not sent.
10. An empty Redfish answer comes as an empty chunked body, not with a Content-Length of 0.
11. A WebSocket of another version than 13 gets a 400. lighttpd's module also takes 8 and 14, and older drafts.
12. With "HTTPS only" set, IPv4 and IPv6 have a socket each, as they have otherwise. lighttpd then has one for both, and
    programs see an IPv4 client as `::ffff:192.0.2.1`.
13. A connection may ask any number of requests, 15 s apart at most. lighttpd closes it after 16, or 5 s.
14. The variables of a CGI program come in alphabetical order.

An RSA key has to have 2048 to 4096 bits. A certificate given to the BMC that this server can't serve, one with a
shorter key say, which lighttpd would take, is replaced as the server starts, by one the BMC makes itself with the
firmware's own `/etc/ssl/CA.sh -newca`. A browser warns of that one, but nobody is locked out, and the server's log says
why it was made. The firmware's start script does the same, before the server, to a certificate whose key is another's
and to every one with an elliptic key. One that has run out it keeps, and so does this server.

## What it withstands

- At most 32 connections at once, 24 of them from one address. A new one takes the place of the one that has waited
  longest for its client; if none waits, it is refused.
- At most 8 CGI programs at once. Others wait up to 30 s for a place, then get a 503.
- 20 s for the handshake and for a request's head, 60 s without a byte of a body or without the client taking a piece of
  its answer, 10 minutes for a program that prints nothing.
- Sessions for TLS's resumption are kept by the clients, in tickets.
- A path is decoded and simplified before anything is looked up, so nothing outside `/web` is reached.
- A fault in one connection ends that connection's thread alone.
- A program whose client goes away before its whole body came is stopped, and its input isn't ended first: a cut upload
  must not look whole to it.
- An update's program leaves the flash to a child. The server goes on reading what such a child prints after the answer
  is over, and sends SIGKILL to a program only 15 minutes after a SIGTERM it didn't heed.

## What was tested, and how

On 23 Dec 2026, in QEMU's `supermicrox11-bmc` machine with a copy of a real X10DRG-Q's flash chip, and from the next day
on that board. All of this used the private tool that this repository was extracted from, whose server is the same code:
only comments, tests and the names of its folders differ. How this version's own image did is in [the main
README](../README.md#what-was-tested-and-how).

**The same answers.** Two emulated BMCs with the same firmware, one with each server, were asked the same 940 requests:
every static file, every CGI program signed out, those that only read signed in, every page, the pages' data, Redfish's
68 addresses, 242 odd requests, and the console's first bytes. Status, headers, their order and the body were the same,
but for what differs between any two BMCs (dates, sessions, tokens) and for the list above. What each server hands to
the programs was compared with a recorder in their place: 24 requests to a CGI program and 60 to the FastCGI program,
each with the same variables. Both start their programs with the same files open, the same folder and the same signals
ignored.

**What it takes.** The emulator's speed isn't the BMC's 400 MHz, so only the comparison counts:

| | lighttpd | this server |
| --- | --- | --- |
| Free memory at its lowest during a 32 MB firmware upload, of 30 MB before it | 4.6 MB | 28.7 MB |
| That upload, until the answer | 9.2 s | 9.8 s |
| A new connection's handshake | 38 ms | 18 ms |
| 4 MiB sent | 236 ms | 125 ms |

The server had 1 MB resident after the comparison, 1.4 MB with 14 connections open, and the small process beside it 0.1
MB. 20,000 connections one after the other, a tenth of them given up in the middle of a program's answer and a tenth
before the handshake, left it at the 960 KB, 10 open files and one thread it had before them. ChaCha20 is preferred
whenever the client knows it, because the processor has nothing for AES.

**Unaligned accesses.** A real ARMv5 processor reads a word at an address that isn't a multiple of 4 wrongly, and says
nothing. The BMC's kernel can report such an access and end the program (`echo 5 > /proc/cpu/alignment`), and does so in
the emulator: a program made for it, which reads one such word, was killed and counted. With that set, this server went
through the whole comparison, TLS with each of its three ciphers and three key exchanges, a firmware upload and 40,000
connections, and not one was counted.

**A browser.** Someone signs in on the BMC's own page, and the remote console is still connected after 45 s of keys and
clicks. The web interface moves to port 8443 on its page for ports, and back, and the console with it. Asked back to a
port it has just left, the BMC says that the port is in use, and takes it when asked again. With lighttpd it does the
same.

**Certificates.** One given on the BMC's page for certificates is served once the BMC has restarted. In place of one
whose key has 1,024 bits, it served one that the BMC had made itself.

**The real board**, since 24 Dec 2026: TLS 1.3 is spoken and 1.2 refused with an alert, port 80 sends to HTTPS, Redfish
answers, and the remote console shows the server's screen at 1920 x 1080. The whole sign-in page takes 0.36 to 0.45 s
with a new connection each time, in five tries. With lighttpd it took 0.57 to 0.67 s, in four.
