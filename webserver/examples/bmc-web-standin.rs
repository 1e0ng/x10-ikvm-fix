//! Stands in for the firmware's programs in this crate's tests (tests/server.rs). Started as a CGI program it does what
//! its file's name says, started as the FastCGI program it answers each request with what it was told of it. It never goes
//! into the firmware.

use std::env;
use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::time::Duration;

use bmc_web::fastcgi::{END_REQUEST, PARAMS, Records, STDIN, STDOUT, record};

/// The bytes that `text`, hexadecimal digits, stands for.
fn bytes(text: &[u8]) -> Vec<u8> {
    let digit = |byte: u8| (byte as char).to_digit(16).expect("a hexadecimal digit") as u8;
    text.chunks(2).map(|pair| digit(pair[0]) << 4 | digit(pair[1])).collect()
}

/// `count` bytes that differ from place to place, so that one lost or moved shows.
fn pattern(count: usize) -> Vec<u8> {
    (0..count).map(|at| (at % 251) as u8).collect()
}

fn cgi(name: &str) -> io::Result<()> {
    let query = env::var_os("QUERY_STRING").unwrap_or_default();
    let (mut input, mut output) = (io::stdin().lock(), io::stdout().lock());
    match name {
        // Everything it was started with.
        "env.cgi" => {
            write!(output, "Content-Type: text/plain\r\n\r\n")?;
            for (name, value) in env::vars_os() {
                writeln!(output, "{}={}", name.as_bytes().escape_ascii(), value.as_bytes().escape_ascii())?;
            }
            let args: Vec<OsString> = env::args_os().collect();
            writeln!(output, "in {} as {args:?}", env::current_dir()?.display())?;
        }
        // The body back, as it comes.
        "echo.cgi" => {
            write!(output, "Content-Type: application/octet-stream\r\n\r\n")?;
            let mut piece = [0; 4096];
            loop {
                match input.read(&mut piece)? {
                    0 => break,
                    count => output.write_all(&piece[..count])?,
                }
                output.flush()?;
            }
        }
        // How much of the body is the tests' pattern, from its start. The first byte is answered at once, so that a test
        // sees when it came.
        "count.cgi" => {
            let (mut piece, mut at, mut same) = ([0; 4096], 0, 0);
            loop {
                let count = input.read(&mut piece)?;
                if at == 0 {
                    write!(output, "Content-Type: text/plain\r\n\r\nbegun ")?;
                    output.flush()?;
                }
                if count == 0 {
                    break;
                }
                same += piece[..count].iter().zip(at..).filter(|(byte, at)| usize::from(**byte) == at % 251).count();
                at += count;
            }
            write!(output, "{same} of {at}")?;
        }
        // The bytes of the query, whatever they are.
        "say.cgi" => output.write_all(&bytes(query.as_bytes()))?,
        "big.cgi" => {
            let count = query.to_str().and_then(|text| text.parse().ok()).expect("a number in the query");
            write!(output, "Content-Type: application/octet-stream\r\nContent-Length: {count}\r\n\r\n")?;
            output.write_all(&pattern(count))?;
        }
        "silent.cgi" => {
            io::copy(&mut input, &mut io::sink())?;
        }
        "killed.cgi" => std::process::abort(),
        // It says who it is and goes on until it is stopped. A body cut short must not look whole to it: it would write
        // that down.
        "hang.cgi" => {
            std::fs::write("hang.pid", std::process::id().to_string())?;
            if query.is_empty() {
                std::thread::sleep(Duration::from_secs(600));
            }
            io::copy(&mut input, &mut io::sink())?;
            std::fs::write("hang.whole", "the input ended")?;
        }
        // It answers without a look at the body.
        "deaf.cgi" => {
            // SAFETY: the standard input is closed once, and not used after.
            drop(unsafe { OwnedFd::from_raw_fd(0) });
            write!(output, "Content-Type: text/plain\r\n\r\nno, thanks")?;
        }
        // It ends, and leaves its output open to a child of its own, which prints a word long after and writes down that
        // it could.
        "leaves.cgi" => {
            write!(output, "Content-Type: text/plain\r\n\r\nleft open")?;
            output.flush()?;
            let late = "sleep 8; echo late && echo printed > late.txt";
            std::process::Command::new("/bin/sh").args(["-c", late]).spawn()?;
        }
        other => panic!("nothing is known of {other}"),
    }
    output.flush()
}

fn fastcgi_answer(stream: &mut UnixStream) -> io::Result<()> {
    let (mut records, mut variables, mut body, mut over) = (Records::default(), Vec::new(), 0, false);
    let mut piece = [0; 4096];
    while !over {
        let count = stream.read(&mut piece)?;
        if count == 0 {
            return Ok(());
        }
        records.read(&piece[..count], |kind, content| match kind {
            PARAMS => variables.extend_from_slice(content),
            STDIN if content.is_empty() => over = true,
            STDIN => body += content.len(),
            _ => {}
        });
    }
    let mut said = String::new();
    let mut rest = variables.as_slice();
    while !rest.is_empty() {
        let mut length = || {
            let size = if rest[0] < 128 { 1 } else { 4 };
            let length = rest[..size].iter().fold(0, |length, byte| length << 8 | usize::from(*byte)) & 0x7fff_ffff;
            rest = &rest[size..];
            length
        };
        let (name, value) = (length(), length());
        said += &format!("{}={}\n", rest[..name].escape_ascii(), rest[name..name + value].escape_ascii());
        rest = &rest[name + value..];
    }
    if said.contains("REQUEST_URI=/redfish/v1/die") {
        std::process::exit(3);
    }
    let whole = match said.split("QUERY_STRING=say").nth(1).and_then(|rest| rest.lines().next()) {
        // The configuration's rewrite adds a slash at the end of the query too.
        Some(digits) => bytes(digits.trim_end_matches('/').as_bytes()),
        None => format!(
            "Status: 200 OK\r\nContent-Type: text/plain\r\n\r\n{said}body={body}\npid={}\nin {}\n",
            std::process::id(),
            env::current_dir()?.display()
        )
        .into_bytes(),
    };
    let mut answer = Vec::new();
    for piece in whole.chunks(1000) {
        record(&mut answer, STDOUT, piece);
    }
    record(&mut answer, STDOUT, b"");
    record(&mut answer, END_REQUEST, &[0; 8]);
    stream.write_all(&answer)
}

fn main() -> io::Result<()> {
    if env::var_os("GATEWAY_INTERFACE").is_some() {
        let program = env::args_os().next().unwrap_or_default();
        let name = Path::new(&program).file_name().and_then(|name| name.to_str()).unwrap_or_default().to_string();
        return cgi(&name);
    }
    assert_eq!(env::var("PHP_FCGI_CHILDREN").as_deref(), Ok("1"), "neither a CGI program nor the FastCGI one");
    // SAFETY: the socket it was given as its standard input, taken once.
    let listener = UnixListener::from(unsafe { OwnedFd::from_raw_fd(0) });
    for stream in listener.incoming() {
        fastcgi_answer(&mut stream?)?;
    }
    Ok(())
}
