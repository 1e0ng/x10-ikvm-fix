//! `flash` (src/flash.rs): which images it takes, what it reads of the BMC's answers, and the update itself against a
//! stand-in for an X10 board's BMC that implements it as 3.90's pages and CGIs do, read from 3.90's own web filesystem:
//! the lock, update mode, the upload and its refusals, the versions, the flash's start with its three preserve
//! options, its progress, the BMC's restart onto the image, and what it serves after. The stand-in serves the files of
//! the image it runs, an image laid out as 3.90's (src/testing.rs), and after a flash those of the image it was sent;
//! it goes away while it restarts, its connections dropped.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use base64::Engine as _;
use http_body_util::{BodyExt, Full};
use hyper::body::{Bytes, Incoming};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Request, Response};
use hyper_util::rt::TokioIo;
use serde_json::json;
use tokio::net::TcpListener;
use x10_ikvm_fix::bmc::Login;
use x10_ikvm_fix::flash::{
    self, Kind, REFUSALS, Timing, Uploaded, checked, fw_versions, lock_granted, plan, progress, progress_body,
    reported, shown, update_body, update_state, uploaded,
};
use x10_ikvm_fix::image::Image;
use x10_ikvm_fix::patch::Firmware;
use x10_ikvm_fix::preview::Log;
use x10_ikvm_fix::{sha256, testing, tls};

/// The login, the cookie of the first session (each restart ends its sessions, and one after it has an `x` more), and the
/// CSRF token, in the stand-in.
const PASSWORD: &str = "s3cr3t-Pa55word";
const SID: &str = "abcdefghijklmno";
const TOKEN: &str = "a-csrf-token-0123456789";

// ---------------------------------------------------------------------------------------------------------------------
// The images.

/// The test firmware, an image laid out as 3.90's in a zip as Supermicro's, and the build of its patch: the image,
/// its zip, the patched image and its report.
struct Built {
    firmware: Firmware,
    bin: Vec<u8>,
    patched: Vec<u8>,
    report: String,
}

fn built() -> &'static Built {
    static BUILT: OnceLock<Built> = OnceLock::new();
    BUILT.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap();
        let bin = testing::web_image();
        let zip = testing::zip("TEST.bin", &bin);
        let firmware = testing::firmware(&bin, &zip);
        let zip_path = dir.path().join("TEST.zip");
        std::fs::write(&zip_path, &zip).unwrap();
        let (ok, said) = x10_ikvm_fix::commands::build(&zip_path, &dir.path().join("out"), &firmware).unwrap();
        assert!(ok, "{said}");
        let patched = std::fs::read(dir.path().join("out/TEST_ikvm-fix.bin")).unwrap();
        let report = std::fs::read_to_string(dir.path().join("out/TEST_ikvm-fix.txt")).unwrap();
        Built { firmware, bin, patched, report }
    })
}

/// The patched image and its report written under `dir`, as `build` writes them: the image's path.
fn build_in(dir: &Path) -> PathBuf {
    let path = dir.join("TEST_ikvm-fix.bin");
    std::fs::write(&path, &built().patched).unwrap();
    std::fs::write(dir.join("TEST_ikvm-fix.txt"), &built().report).unwrap();
    path
}

#[test]
fn only_supermicros_390_or_a_build_its_report_vouches_for_is_taken() {
    let firmware = &built().firmware;
    let dir = tempfile::tempdir().unwrap();

    let original = dir.path().join("TEST.bin");
    std::fs::write(&original, &built().bin).unwrap();
    let image = checked(&original, firmware).unwrap();
    assert_eq!(image.kind, Kind::Original);
    assert_eq!(image.version_code, "0390");
    assert!(
        image.said[0].starts_with("ok the image TEST.bin is Supermicro's own TEST.bin: 33554432 bytes, SHA-256 "),
        "{:?}",
        image.said
    );
    assert!(image.said.iter().any(|line| line == "ok the 3 files the patch changes are 3.90's own: /novnc/include/keyboard.js, /page/man_ikvm_html5_bootstrap.www, /lib/libipmi.so"));
    assert_eq!(
        image.scripts,
        [("/novnc/include/keyboard.js".to_string(), sha256(testing::KEYBOARD.as_bytes()))],
        "what 3.90's BMC serves"
    );
    assert_eq!(image.pages, [("man_ikvm_html5_bootstrap".to_string(), testing::PAGE.to_string())]);

    let path = build_in(dir.path());
    let image = checked(&path, firmware).unwrap();
    assert_eq!(image.kind, Kind::Built { report: dir.path().join("TEST_ikvm-fix.txt") });
    assert_eq!(image.sha256, sha256(&built().patched));
    assert_eq!(image.name, "TEST_ikvm-fix.bin");
    for line in [
        "ok it reads whole: every image's CRC-32, the uImage's, both cramfs's and ATEN's footer, version 3.90",
        "ok a repack with no change is the same 33554432 bytes",
        "ok the 3 files the patch changes are the patch's: /novnc/include/keyboard.js, /page/man_ikvm_html5_bootstrap.www, /lib/libipmi.so",
        "ok each of the table's 106 keys comes out through the BMC's Keymap as its own USB HID usage",
    ] {
        assert!(image.said.iter().any(|said| said == line), "{line:?} in {:#?}", image.said);
    }
    assert_eq!(
        image.scripts,
        [("/novnc/include/keyboard.js".to_string(), sha256(testing::keyboard_patched().as_bytes()))],
        "what the patched BMC serves"
    );
    assert_eq!(image.pages, [("man_ikvm_html5_bootstrap".to_string(), testing::PAGE_PATCHED.to_string())]);

    let refused = |path: &Path| format!("{:#}", checked(path, firmware).unwrap_err());
    // Its report giving another SHA-256.
    let sha = sha256(&built().patched);
    std::fs::write(dir.path().join("TEST_ikvm-fix.txt"), built().report.replace(&sha, &"0".repeat(64))).unwrap();
    assert!(
        refused(&path).contains(&format!(
            "its report, {}, gives 33554432 bytes, SHA-256 {}",
            dir.path().join("TEST_ikvm-fix.txt").display(),
            "0".repeat(64)
        )),
        "{}",
        refused(&path)
    );
    // No report beside it.
    std::fs::remove_file(dir.path().join("TEST_ikvm-fix.txt")).unwrap();
    assert!(
        refused(&path).contains("isn't Supermicro's TEST.bin, and no build's report is beside it"),
        "{}",
        refused(&path)
    );
    // Another file whose name a report vouches for: the bytes count.
    std::fs::write(dir.path().join("TEST_ikvm-fix.txt"), &built().report).unwrap();
    let mut other = built().patched.clone();
    other[0x10_0000] = 1;
    std::fs::write(&path, &other).unwrap();
    assert!(refused(&path).contains("gives 33554432 bytes, SHA-256"), "{}", refused(&path));
    // A report of something else.
    std::fs::write(&path, &built().patched).unwrap();
    std::fs::write(
        dir.path().join("TEST_ikvm-fix.txt"),
        built().report.replace("patched by x10-ikvm-fix", "patched by hand"),
    )
    .unwrap();
    assert!(refused(&path).contains("isn't a report of `x10-ikvm-fix build`"), "{}", refused(&path));
    // A name the upload page won't take.
    let zip = dir.path().join("TEST.zip");
    std::fs::write(&zip, &built().bin).unwrap();
    assert!(refused(&zip).contains("the upload page takes a file whose name ends .bin alone"), "{}", refused(&zip));
}

#[test]
fn a_builds_report_gives_its_size_and_sha256() {
    let report = "…\n\nok the patched image: 33554432 bytes, SHA-256 ef929299df14369ddfa72100ca52c2f9a6d1b05b39d6c785e4e66894b6a2b5ae; 7 byte range(s) differ\n";
    assert_eq!(
        reported(report),
        Some((33_554_432, "ef929299df14369ddfa72100ca52c2f9a6d1b05b39d6c785e4e66894b6a2b5ae".to_string()))
    );
    assert_eq!(reported(&built().report), Some((33_554_432, sha256(&built().patched))));
    assert_eq!(
        reported(
            "ok the patched image: 33554432 bytes, SHA-256 EF929299DF14369DDFA72100CA52C2F9A6D1B05B39D6C785E4E66894B6A2B5AE;"
        ),
        None
    );
    assert_eq!(reported("ok the patched image: 33554432 bytes, SHA-256 ef929299;"), None);
    assert_eq!(reported("ok the image: 33554432 bytes"), None);
}

// ---------------------------------------------------------------------------------------------------------------------
// What the BMC answers, as its pages read it.

#[test]
fn the_bmcs_answers_are_read_as_the_update_pages_read_them() {
    assert!(lock_granted("<?xml version=\"1.0\"?>\n<IPMI>\n  <LOCK_FW_UPLOAD RES=\"1\"/>\n</IPMI>\n").unwrap());
    assert!(!lock_granted("<IPMI><LOCK_FW_UPLOAD RES=\"0\"/></IPMI>").unwrap());
    assert!(
        !lock_granted("<IPMI><LOCK_FW_UPLOAD RES=\"01\"/></IPMI>").unwrap(),
        "the page compares it with '1' as text"
    );
    assert!(lock_granted("<html>the login page</html>").is_err());

    assert_eq!(
        fw_versions("<IPMI>\n<FW_VERSION NEW=\"0390\" OLD=\"0390\"/>\n</IPMI>").unwrap(),
        ("0390".to_string(), "0390".to_string())
    );
    assert_eq!(shown("0390"), "03.90", "as main_fw_check_version shows it");
    assert!(fw_versions("<IPMI></IPMI>").is_err());

    assert_eq!(progress("<?xml version=\"1.0\"?>\n<IPMI>\n  <percent>42</percent>\n</IPMI>\n").unwrap(), 42);
    assert_eq!(progress("<?xml version=\"1.0\"?>\n<IPMI>\n  <percent>100</percent>\n</IPMI>\n").unwrap(), 100);
    assert_eq!(
        progress("<IPMI><percent>42</percent><status>1</status></IPMI>").unwrap(),
        421,
        "all of its text, as the page reads it: a status comes with the BIOS's alone, fwtype=1"
    );
    assert!(progress("<html>session timeout</html>").is_err());

    assert!(!update_state(&json!({"Status": {"State": "Enabled", "Health": "OK"}, "Version": "3.90"})).0);
    for inventory in [
        json!({"Status": {"State": "Updating"}}),
        json!({"Status": {"State": "Enabled"}, "UpdateStatus": "ReadyToUpdate"}),
        json!({"UpdateStatus": "42%"}),
    ] {
        assert!(update_state(&inventory).0, "{inventory}");
    }
    assert_eq!(
        update_state(&json!({"Status": {"State": "Enabled"}, "UpdateStatus": "UpdateFailed"})).1,
        "its Status.State \"Enabled\", its UpdateStatus \"UpdateFailed\""
    );
    assert_eq!(update_state(&json!({})).1, "its Status.State not given, its UpdateStatus not given");
}

/// A refusal's `alert`, each with the line [`REFUSALS`] knows its page by.
const CHK2: &str = "alert ('Error!\\nUpdate package type mismatch!');";
const CHK3: &str = "alert ('Error!\\nThis update package is not compatible with your system configuration.');";
const CHK4: &str = "alert ('Error!\\nUpdate package verification failed!');";
const CHK5: &str = "alert ('Error!\\nCannot downgrade to this update package version!');";

/// A page as the BMC's CGI serves it: its CSRF script before `</body>`.
fn with_csrf(page: &str) -> String {
    page.replace("</body>", &format!("<script>SmcCsrfInsert (\"CSRF_TOKEN\", \"{TOKEN}\");</script></body>"))
}

fn refusal_page(alert: &str) -> String {
    with_csrf(&format!(
        "<html>\n<head>\n    <script type=\"text/javascript\">\n    function PageInit ()\n    {{\n        {alert}\n        location.href = \"/cgi/logout.cgi\";\n    }}\n    </script>\n</head>\n<body onload= 'PageInit()'>\n</body>\n</html>\n"
    ))
}

/// main_fw_check_version, as much of it as says what it is: it asks the versions and posts the flash's start.
fn check_page() -> String {
    with_csrf(
        "<html><head><script>\nask ('/cgi/ipmi.cgi', 'UPLOAD_FW_VERSION.XML');\nstart ('/cgi/oem_firmware_update.cgi');\n</script></head><body>\n</body>\n</html>\n",
    )
}

#[test]
fn the_uploads_answer_is_the_check_page_or_a_refusal() {
    assert_eq!(uploaded(&check_page()), Uploaded::Taken);
    for (alert, page) in
        [(CHK2, "fw_upload_chk2"), (CHK3, "fw_upload_chk3"), (CHK4, "fw_upload_chk4"), (CHK5, "fw_upload_chk5")]
    {
        match uploaded(&refusal_page(alert)) {
            Uploaded::Refused(refusal) => assert_eq!(refusal.page, page),
            other => panic!("{page}: {other:?}"),
        }
    }
    assert_eq!(
        REFUSALS.iter().find(|refusal| refusal.page == "fw_upload_chk4").unwrap().why,
        "signature verification failed on this fw image"
    );
    assert_eq!(uploaded("<html><body>500 - Internal Server Error</body></html>"), Uploaded::Neither);
}

#[test]
fn the_flash_starts_with_all_three_preserve_options_as_the_page_posts_them() {
    // 14 Dec 2026, 05:20:00 UTC, a Monday.
    let at = 1_797_225_600;
    assert_eq!(
        update_body(at),
        "preserve_config=1&preserve_sdr=1&preserve_ssl=1&timeStamp=Mon%20Dec%2014%202026%2005%3A20%3A00%20GMT%2B0000%20(Coordinated%20Universal%20Time)"
    );
    assert_eq!(
        progress_body(at),
        "fwtype=0&time_stamp=Mon%20Dec%2014%202026%2005%3A20%3A00%20GMT%2B0000%20(Coordinated%20Universal%20Time)"
    );
}

// ---------------------------------------------------------------------------------------------------------------------
// The stand-in BMC.

/// How the stand-in takes the upload.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Upload {
    Takes,
    /// Answered with this refusal's page.
    Refuses(&'static str),
}

/// What the stand-in does after the flash.
#[derive(Debug, Clone, Copy, PartialEq)]
enum After {
    /// Restarts onto the image it was sent.
    ComesBack,
    /// Goes away for good.
    NeverBack,
    /// Restarts onto 3.89 and 3.90's own files, as if the flash hadn't written.
    Unwritten,
    /// Refuses it before anything is erased, its progress at 255, and restarts as it was, as a build of ours does that
    /// can't hold the system it runs in memory.
    Refuses,
}

/// How the stand-in answers the flash's start.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Starts {
    /// At once.
    Answered,
    /// Never, the flash running all the same, as a real BMC did on 14 and 23 Dec 2026.
    Unanswered,
    /// With an HTTP error, the flash running all the same.
    Failed,
    /// After a while, with main_fw_reset, the flash not started.
    RefusedLate,
}

/// What the stand-in does when it is reset before the update.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Resets {
    /// Restarts, forgetting its lock, its mode and what was uploaded.
    Restarts,
    /// The same, its answer the web server's own error, as the restart stops the program that answers; the op.cgi before
    /// it answered so too, as 3.90's now and then is.
    CutShort,
    /// Says so and goes on running.
    Not,
    /// Refuses, as for a token it doesn't know.
    Refused,
    /// Answers nobody for a while and goes on running, as one short of memory may.
    Slow,
    /// Restarts, its pages answered with an error from then on.
    Broken,
    /// Goes away for good.
    NeverBack,
}

/// A request the stand-in was sent, and when.
#[derive(Debug, Clone)]
struct Call {
    at: Instant,
    method: String,
    target: String,
    cookie: String,
    token: String,
    body: Vec<u8>,
}

/// What the BMC runs: its version, as Redfish says it, and the files of its web filesystem.
struct Running {
    version: String,
    files: BTreeMap<String, Vec<u8>>,
}

impl Running {
    fn of(image: &[u8]) -> Running {
        let image = Image::parse(image).unwrap();
        let files =
            image.web.files().iter().map(|node| (node.path.clone(), image.web.read(&node.path).unwrap())).collect();
        Running { version: format!("{}.{:02x}", image.footer.major, image.footer.minor), files }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Down {
    Up,
    /// Drops this many more, connections and requests alike, then answers again: counted, not timed, so that a busy
    /// machine can't miss it.
    Dropping(u32),
    Forever,
}

struct State {
    running: Running,
    locked: bool,
    update_mode: bool,
    uploaded: Option<Vec<u8>>,
    flashing: Option<Vec<u8>>,
    preserved: Option<String>,
    progress: u32,
    down: Down,
    /// How many times it has restarted, each time forgetting its sessions.
    restarts: usize,
    /// Restarted, and sent nothing big since: what its memory is short of after days of running, it has now.
    fresh: bool,
    /// Whether it was so when it took the upload.
    took_fresh: Option<bool>,
}

struct StandIn {
    origin: String,
    upload: Upload,
    after: After,
    starts: Starts,
    resets: Resets,
    calls: Mutex<Vec<Call>>,
    state: Mutex<State>,
}

type Answer = Result<Response<Full<Bytes>>, std::io::Error>;

fn answer(status: u16, headers: &[(&str, &str)], body: impl Into<Bytes>) -> Answer {
    let mut response = Response::builder().status(status);
    for (name, value) in headers {
        response = response.header(*name, *value);
    }
    Ok(response.body(Full::new(body.into())).unwrap())
}

fn xml(inner: &str) -> Answer {
    answer(
        200,
        &[("content-type", "application/xml")],
        format!("<?xml version=\"1.0\"?>\n<IPMI>\n  {inner}\n</IPMI>\n"),
    )
}

/// `template` as the BMC's CGI serves it: each `$(TAG)` filled in, and its CSRF script.
fn filled(template: &str) -> String {
    let mut page = String::new();
    let mut rest = template;
    while let Some(start) = rest.find("$(") {
        let end = start + rest[start..].find(')').unwrap();
        page.push_str(&rest[..start]);
        page.push_str(if &rest[start + 2..end] == "SID" { "c2Vzc2lvbi12YWx1ZQ==" } else { "filled" });
        rest = &rest[end + 1..];
    }
    page.push_str(rest);
    with_csrf(&page)
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|window| window == needle)
}

fn rfind(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    (0..=haystack.len().checked_sub(needle.len())?).rev().find(|&at| &haystack[at..at + needle.len()] == needle)
}

/// The upload's form as the stand-in reads it: its file input's name, the file's name, its content type and bytes,
/// then the CSRF token that ends it.
fn form(content_type: &str, body: &[u8]) -> Option<(String, String, String, Vec<u8>, String)> {
    let boundary = content_type.strip_prefix("multipart/form-data; boundary=")?;
    let rest = body.strip_prefix(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"").as_bytes())?;
    let head_end = find(&rest[..rest.len().min(1024)], b"\r\n\r\n")?;
    let head = std::str::from_utf8(&rest[..head_end]).ok()?;
    let (field, after) = head.split_once("\"; filename=\"")?;
    let (file_name, after) = after.split_once("\"\r\n")?;
    let kind = after.strip_prefix("Content-Type: ")?;
    let content = &rest[head_end + 4..];
    let csrf = format!("\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"CSRF_TOKEN\"\r\n\r\n");
    let at = rfind(content, csrf.as_bytes())?;
    let token =
        std::str::from_utf8(&content[at + csrf.len()..]).ok()?.strip_suffix(&format!("\r\n--{boundary}--\r\n"))?;
    Some((field.to_string(), file_name.to_string(), kind.to_string(), content[..at].to_vec(), token.to_string()))
}

impl StandIn {
    async fn start(upload: Upload, after: After) -> Arc<StandIn> {
        StandIn::starting(upload, after, Starts::Answered).await
    }

    async fn starting(upload: Upload, after: After, starts: Starts) -> Arc<StandIn> {
        StandIn::resetting(upload, after, starts, Resets::Restarts).await
    }

    async fn resetting(upload: Upload, after: After, starts: Starts, resets: Resets) -> Arc<StandIn> {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let state = State {
            running: Running::of(&built().bin),
            locked: false,
            update_mode: false,
            uploaded: None,
            flashing: None,
            preserved: None,
            progress: 0,
            down: Down::Up,
            restarts: 0,
            fresh: false,
            took_fresh: None,
        };
        let bmc = Arc::new(StandIn {
            origin: format!("http://{}", listener.local_addr().unwrap()),
            upload,
            after,
            starts,
            resets,
            calls: Mutex::default(),
            state: Mutex::new(state),
        });
        let serving = bmc.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                // While it restarts, a connection is dropped as it is made.
                if serving.down() {
                    continue;
                }
                let bmc = serving.clone();
                tokio::spawn(async move {
                    let service = service_fn(move |request| {
                        let bmc = bmc.clone();
                        async move {
                            let start = request.uri().path() == "/cgi/oem_firmware_update.cgi";
                            let said = bmc.answer(request).await;
                            match bmc.starts {
                                Starts::Unanswered if start => std::future::pending().await,
                                Starts::Failed if start => return answer(500, &[], ""),
                                Starts::RefusedLate if start => tokio::time::sleep(Duration::from_millis(400)).await,
                                _ => {}
                            }
                            said
                        }
                    });
                    let _ = http1::Builder::new().serve_connection(TokioIo::new(stream), service).await;
                });
            }
        });
        bmc
    }

    fn login(&self) -> Login {
        // A stand-in on plain HTTP: no certificate to take or refuse.
        Login::new(&self.origin, "ADMIN", PASSWORD, tls::any())
    }

    fn down(&self) -> bool {
        let mut state = self.state.lock().unwrap();
        match state.down {
            Down::Up | Down::Dropping(0) => false,
            Down::Dropping(left) => {
                state.down = Down::Dropping(left - 1);
                true
            }
            Down::Forever => true,
        }
    }

    fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }

    async fn answer(&self, request: Request<Incoming>) -> Answer {
        if self.down() {
            return Err(std::io::Error::other("restarting"));
        }
        let header =
            |name: &str| request.headers().get(name).and_then(|value| value.to_str().ok()).unwrap_or("").to_string();
        let (cookie, token, authorization, content_type) =
            (header("cookie"), header("csrf_token"), header("authorization"), header("content-type"));
        let method = request.method().to_string();
        let target = request.uri().path_and_query().unwrap().to_string();
        let path = request.uri().path().to_string();
        let query = request.uri().query().unwrap_or("").to_string();
        let body = request.into_body().collect().await.map_err(std::io::Error::other)?.to_bytes().to_vec();
        self.calls.lock().unwrap().push(Call {
            at: Instant::now(),
            method: method.clone(),
            target,
            cookie: cookie.clone(),
            token: token.clone(),
            body: body.clone(),
        });
        let text = String::from_utf8_lossy(&body).into_owned();
        let mut state = self.state.lock().unwrap();
        let session = format!("SID={SID}{}", "x".repeat(state.restarts));
        let signed_in = cookie == session;
        let csrf = signed_in && token == TOKEN;
        match (method.as_str(), path.as_str()) {
            ("GET", "/") => answer(200, &[("content-type", "text/html")], "<html><body>the login page</body></html>"),
            ("POST", "/cgi/login.cgi") if text == format!("name=ADMIN&pwd={PASSWORD}") => answer(
                200,
                &[
                    ("set-cookie", "SID=; expires=Thursday,01-Jan-1970 00:00:00 GMT; ;Secure; HttpOnly"),
                    ("set-cookie", &format!("{session}; path=/ ; ;Secure; HttpOnly")),
                ],
                "<script>self.location = \"../cgi/url_redirect.cgi?url_name=mainmenu\";</script>",
            ),
            ("POST", "/cgi/login.cgi") => answer(
                200,
                &[("set-cookie", "SID=; expires=Thursday,01-Jan-1970 00:00:00 GMT;")],
                "<form name=\"form1\">",
            ),
            ("GET", "/cgi/logout.cgi") => answer(200, &[], ""),
            ("GET", "/redfish/v1/Managers/1" | "/redfish/v1/UpdateService/SmcFirmwareInventory/BMC") => {
                let basic =
                    format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("ADMIN:{PASSWORD}")));
                if authorization != basic {
                    return answer(401, &[], "");
                }
                let json = if path.ends_with("Managers/1") {
                    json!({"Id": "1", "ManagerType": "BMC", "FirmwareVersion": state.running.version})
                } else {
                    json!({"Id": "BMC", "Status": {"State": "Enabled", "Health": "OK"}, "Version": state.running.version})
                };
                answer(200, &[("content-type", "application/json")], json.to_string())
            }
            ("GET", "/cgi/url_redirect.cgi") if self.resets == Resets::Broken && state.restarts > 0 => {
                answer(500, &[], "")
            }
            (_, _) if !signed_in => answer(200, &[], "<html><body onload= 'logout_alert()'></body></html>"),
            ("GET", "/cgi/url_redirect.cgi") => {
                let page = query.strip_prefix("url_name=").unwrap().to_string();
                if page == "main_fw_upload" {
                    state.update_mode = state.locked;
                    return answer(
                        200,
                        &[],
                        with_csrf(
                            "<html><body><form name=\"form1\" action=\"/cgi/oem_firmware_upload.cgi\" method=\"post\" enctype=\"multipart/form-data\">\n<input type=\"file\" name=\"form1\" id=\"file_upload\" />\n</form></body></html>",
                        ),
                    );
                }
                match state.running.files.get(&format!("/page/{page}.www")) {
                    Some(template) => {
                        answer(200, &[("content-type", "text/html")], filled(&String::from_utf8_lossy(template)))
                    }
                    None => answer(
                        200,
                        &[("content-type", "text/html")],
                        with_csrf(&format!("<html><body>the page {page}</body></html>")),
                    ),
                }
            }
            ("POST", "/cgi/ipmi.cgi") if !csrf => answer(500, &[], ""),
            ("POST", "/cgi/ipmi.cgi") if text.starts_with("LOCK_UPLOAD_FW.XML=(0%2C0)&time_stamp=") => {
                let granted = !state.locked;
                state.locked = true;
                xml(&format!("<LOCK_FW_UPLOAD RES=\"{}\"/>", u8::from(granted)))
            }
            ("POST", "/cgi/ipmi.cgi") if text.starts_with("UPLOAD_FW_VERSION.XML=(0%2C0)&time_stamp=") => {
                let new = state.uploaded.as_ref().map_or("0000".to_string(), |image| {
                    let image = Image::parse(image).unwrap();
                    format!("{:02x}{:02x}", image.footer.major, image.footer.minor)
                });
                xml(&format!("<FW_VERSION NEW=\"{new}\" OLD=\"0390\"/>"))
            }
            ("POST", "/cgi/oem_firmware_upload.cgi") => {
                let Some((field, _, _, file, form_token)) = form(&content_type, &body) else {
                    return answer(500, &[], "");
                };
                if !signed_in || form_token != TOKEN || field != "form1" || !state.update_mode {
                    return answer(500, &[], "");
                }
                state.locked = false;
                match self.upload {
                    Upload::Refuses(alert) => answer(200, &[("content-type", "text/html")], refusal_page(alert)),
                    Upload::Takes => {
                        state.took_fresh = Some(state.fresh);
                        state.fresh = false;
                        state.uploaded = Some(file);
                        answer(200, &[("content-type", "text/html")], check_page())
                    }
                }
            }
            ("GET", "/cgi/op.cgi") if self.resets == Resets::CutShort => answer(500, &[], ""),
            ("GET", "/cgi/op.cgi") => answer(200, &[], ""),
            // It restarts whatever it does then, forgetting its sessions, its lock, its mode and what was uploaded.
            ("POST", "/cgi/BMCReset.cgi") if csrf => {
                match self.resets {
                    Resets::Not => return answer(200, &[], ""),
                    Resets::Refused => return answer(403, &[], ""),
                    Resets::Slow => {
                        state.down = Down::Dropping(3);
                        return answer(200, &[], "");
                    }
                    Resets::Restarts | Resets::CutShort | Resets::Broken | Resets::NeverBack => {}
                }
                state.restarts += 1;
                state.locked = false;
                state.update_mode = false;
                state.uploaded = None;
                state.fresh = true;
                state.down = match self.resets {
                    Resets::NeverBack => Down::Forever,
                    _ => Down::Dropping(3),
                };
                match self.resets {
                    Resets::CutShort => answer(500, &[], ""),
                    _ => answer(200, &[("content-type", "text/html")], "\n"),
                }
            }
            ("POST", "/cgi/oem_firmware_update.cgi") if csrf && self.starts == Starts::RefusedLate => {
                answer(200, &[("content-type", "text/html")], with_csrf("<form action=\"/cgi/BMCReset.cgi\"></form>"))
            }
            ("POST", "/cgi/oem_firmware_update.cgi") if csrf && state.uploaded.is_some() => {
                state.preserved = Some(text.split("&timeStamp=").next().unwrap().to_string());
                state.flashing = state.uploaded.take();
                state.progress = 0;
                answer(200, &[("content-type", "text/html")], "\n")
            }
            ("POST", "/cgi/upgrade_process.cgi") if csrf && text.starts_with("fwtype=0&time_stamp=") => {
                let percent = if self.after == After::Refuses { 255 } else { state.progress };
                if state.flashing.is_some() {
                    state.progress = (percent + 50).min(100);
                }
                if percent >= 100 {
                    // The poll that reads 100 has the BMC restart onto what it flashed; a refusal, as it was.
                    let flashed = state.flashing.take().unwrap();
                    match self.after {
                        After::ComesBack => state.running = Running::of(&flashed),
                        After::Unwritten => state.running.version = "3.89".to_string(),
                        After::NeverBack | After::Refuses => {}
                    }
                    state.restarts += 1;
                    state.down = if self.after == After::NeverBack { Down::Forever } else { Down::Dropping(3) };
                }
                xml(&format!("<percent>{percent}</percent>"))
            }
            ("GET", _) => match state.running.files.get(&path) {
                Some(file) => answer(200, &[("content-type", "application/javascript")], file.clone()),
                None => answer(404, &[], ""),
            },
            _ => answer(404, &[], ""),
        }
    }
}

/// Timings for a stand-in, in milliseconds.
const QUICK: Timing = Timing {
    upload_within: Duration::from_secs(60),
    start_within: Duration::from_secs(5),
    progress_every: Duration::from_millis(20),
    progress_within: Duration::from_secs(5),
    flash_within: Duration::from_secs(30),
    progress_failures: 5,
    away_every: Duration::from_millis(20),
    away_within: Duration::from_secs(5),
    back_every: Duration::from_millis(50),
    back_within: Duration::from_millis(1500),
    answer_within: Duration::from_secs(5),
    settle: Duration::from_millis(10),
    verify_tries: 3,
    verify_every: Duration::from_millis(100),
};

/// The lines said, and the log that keeps them.
fn collected() -> (Arc<Mutex<Vec<String>>>, Log) {
    let lines = Arc::new(Mutex::new(Vec::new()));
    let kept = lines.clone();
    (lines, Arc::new(move |line| kept.lock().unwrap().push(line)))
}

/// The calls, each as `METHOD path`, with the op an /cgi/ipmi.cgi post asks.
fn asked(calls: &[Call]) -> Vec<String> {
    calls
        .iter()
        .map(|call| {
            let body = String::from_utf8_lossy(&call.body);
            match call.target.as_str() {
                "/cgi/ipmi.cgi" => format!("{} {} {}", call.method, call.target, body.split('=').next().unwrap()),
                _ => format!("{} {}", call.method, call.target),
            }
        })
        .collect()
}

/// No line says the password, the session's cookie or its CSRF token.
fn says_no_secret(lines: &[String]) {
    for line in lines {
        assert!(!line.contains(PASSWORD) && !line.contains(SID) && !line.contains(TOKEN), "{line}");
    }
}

/// The update's own pages and CGIs, none of which the dry run is to touch.
const UPDATE: &[&str] = &[
    "main_fw_update",
    "topmenu_fw_update",
    "main_fw_upload",
    "fw_upload_chk",
    "main_fw_check_version",
    "main_fw_upgrade",
    "main_fw_reset",
    "oem_firmware_upload.cgi",
    "oem_firmware_update.cgi",
    "upgrade_process.cgi",
    "firmware_upload.cgi",
    "LOCK_UPLOAD_FW.XML",
    "UPLOAD_FW_VERSION.XML",
    "BMCReset.cgi",
];

#[tokio::test]
async fn the_dry_run_checks_the_image_reads_the_bmc_and_touches_no_update_page() {
    let bmc = StandIn::start(Upload::Takes, After::ComesBack).await;
    let dir = tempfile::tempdir().unwrap();
    let image = build_in(dir.path());
    let (lines, log) = collected();
    assert!(flash::dry_run(&bmc.login(), &image, &built().firmware, &Timing::BMC, &log).await.unwrap());

    let calls = bmc.calls();
    assert_eq!(
        asked(&calls),
        ["POST /cgi/login.cgi", "GET /redfish/v1/Managers/1", "GET /redfish/v1/UpdateService/SmcFirmwareInventory/BMC"]
            .into_iter()
            .chain(std::iter::once(
                calls
                    .last()
                    .map(|call| call.target.as_str())
                    .filter(|target| target.starts_with("/cgi/logout.cgi?time_stamp="))
                    .map_or("", |_| "logout")
            ))
            .map(|said| if said == "logout" {
                format!("GET {}", calls.last().unwrap().target)
            } else {
                said.to_string()
            })
            .collect::<Vec<_>>()
    );
    for call in &calls {
        assert!(
            UPDATE
                .iter()
                .all(|update| !call.target.contains(update) && !String::from_utf8_lossy(&call.body).contains(update)),
            "{call:?}"
        );
    }
    let lines = lines.lock().unwrap().clone();
    for line in [
        "ok a repack with no change is the same 33554432 bytes",
        "done POST /cgi/login.cgi: signed in",
        "done GET /redfish/v1/Managers/1: HTTP 200",
        "ok the BMC runs 3.90",
        "ok no update is under way: its Status.State \"Enabled\", its UpdateStatus not given",
        "done GET /cgi/logout.cgi: signed out",
        "Nothing was written: no update page was opened",
    ] {
        assert!(lines.iter().any(|said| said == line), "{line:?} in {lines:#?}");
    }
    let steps: Vec<&String> = lines.iter().filter(|line| line.starts_with("  ")).collect();
    assert_eq!(steps.len(), 9, "{lines:#?}");
    assert!(steps[0].starts_with("  0. the restart first: the lock as in step 1, so never under another's update; then GET /cgi/url_redirect.cgi?url_name=main_bmcreset, GET /cgi/op.cgi and POST /cgi/BMCReset.cgi, its \"Unit Reset\"; gone and back as in step 7; then 60 s, and on only if the BMC doesn't know that session any more, "), "{}", steps[0]);
    assert!(steps[1].contains("GET /cgi/url_redirect.cgi?url_name=main_fw_update, then POST /cgi/ipmi.cgi LOCK_UPLOAD_FW.XML=(0,0)&time_stamp=…"));
    assert!(
        steps[3].contains(
            "POST /cgi/oem_firmware_upload.cgi, multipart/form-data, form1 = TEST_ikvm-fix.bin (33554432 bytes"
        )
    );
    assert!(steps[5].contains("preserve_config=1&preserve_sdr=1&preserve_ssl=1"), "{}", steps[5]);
    assert!(steps[6].contains("POST /cgi/upgrade_process.cgi fwtype=0&time_stamp=… every 3 s, each 6 s at most, until it reads 100, 20 minutes at most"), "{}", steps[6]);
    assert!(steps[7].contains("every 10 s until it doesn't answer, 5 minutes at most, then every 20 s until it answers again, 10 minutes at most"), "{}", steps[7]);
    says_no_secret(&lines);
}

#[tokio::test]
async fn write_takes_the_pages_steps_in_order_keeps_all_three_preserve_options_and_checks_the_result() {
    let bmc = StandIn::start(Upload::Takes, After::ComesBack).await;
    let dir = tempfile::tempdir().unwrap();
    let image = build_in(dir.path());
    let (lines, log) = collected();
    let flashed = flash::write(&bmc.login(), &image, &built().firmware, &QUICK, &log).await.unwrap();
    let lines = lines.lock().unwrap().clone();
    assert!(flashed, "{lines:#?}");

    let calls = bmc.calls();
    let asked: Vec<String> = asked(&calls)
        .into_iter()
        .filter(|call| call != "GET /")
        .map(|call| call.split("?time_stamp=").next().unwrap().to_string())
        .collect();
    let mut expected: Vec<&str> = vec![
        "POST /cgi/login.cgi",
        "GET /redfish/v1/Managers/1",
        "GET /redfish/v1/UpdateService/SmcFirmwareInventory/BMC",
        "GET /cgi/url_redirect.cgi?url_name=main_fw_update",
        "POST /cgi/ipmi.cgi LOCK_UPLOAD_FW.XML",
        // The restart first, by the session with the lock, which it frees.
        "GET /cgi/url_redirect.cgi?url_name=main_bmcreset",
        "GET /cgi/op.cgi",
        "POST /cgi/BMCReset.cgi",
        // Asked by that session again, which the BMC no longer knows once it has restarted.
        "GET /cgi/url_redirect.cgi?url_name=main_fw_update",
        "POST /cgi/login.cgi",
        "GET /cgi/url_redirect.cgi?url_name=main_fw_update",
        "POST /cgi/ipmi.cgi LOCK_UPLOAD_FW.XML",
        "GET /cgi/url_redirect.cgi?url_name=topmenu_fw_update",
        "GET /cgi/url_redirect.cgi?url_name=main_fw_upload",
        "POST /cgi/oem_firmware_upload.cgi",
        "POST /cgi/ipmi.cgi UPLOAD_FW_VERSION.XML",
        "POST /cgi/oem_firmware_update.cgi",
        "GET /cgi/url_redirect.cgi?url_name=main_fw_upgrade",
    ];
    expected.extend(["POST /cgi/upgrade_process.cgi"; 3]);
    expected.extend([
        "GET /redfish/v1/Managers/1",
        "POST /cgi/login.cgi",
        "GET /cgi/url_redirect.cgi?url_name=man_ikvm_html5_bootstrap",
        "GET /novnc/include/keyboard.js",
        "GET /cgi/logout.cgi",
    ]);
    assert_eq!(asked, expected, "{lines:#?}");
    assert_eq!(bmc.state.lock().unwrap().took_fresh, Some(true), "the upload went to a BMC just restarted");

    // The upload: the image whole as its file, as a browser sends it, then the upload page's token.
    let upload = calls.iter().find(|call| call.target == "/cgi/oem_firmware_upload.cgi").unwrap();
    let boundary =
        String::from_utf8_lossy(&upload.body[2..upload.body.iter().position(|&byte| byte == b'\r').unwrap()])
            .into_owned();
    let (field, name, kind, file, token) = form(&format!("multipart/form-data; boundary={boundary}"), &upload.body)
        .expect("the form as a browser posts it");
    assert_eq!(
        (field.as_str(), name.as_str(), kind.as_str(), token.as_str()),
        ("form1", "TEST_ikvm-fix.bin", "application/octet-stream", TOKEN)
    );
    assert!(file == built().patched, "the image, byte for byte");
    // The three preserve options, all kept, as the page posts them with its boxes checked.
    assert_eq!(bmc.state.lock().unwrap().preserved.as_deref(), Some("preserve_config=1&preserve_sdr=1&preserve_ssl=1"));
    // Each request of the session's with its cookie, and each script's question with the page's token, as a browser's.
    for call in calls
        .iter()
        .filter(|call| !call.target.starts_with("/redfish/") && call.target != "/" && call.target != "/cgi/login.cgi")
    {
        assert!(call.cookie.starts_with(&format!("SID={SID}")), "{} {}", call.method, call.target);
        if call.method == "POST" && call.target != "/cgi/oem_firmware_upload.cgi" {
            assert_eq!(call.token, TOKEN, "{} {}", call.method, call.target);
        }
    }
    // The restart waited for over HTTPS, then the BMC serving the image.
    assert!(calls.iter().any(|call| call.target == "/"), "it answered again");
    for line in [
        "ok the update lock is this session's",
        "done POST /cgi/BMCReset.cgi, its \"Unit Reset\", before the update: it answered: ",
        "ok the BMC has restarted: it doesn't know the session from before its reset any more",
        "ok the BMC is in update mode, its upload page open",
        "done POST /cgi/oem_firmware_upload.cgi, multipart/form-data: form1 = TEST_ikvm-fix.bin, 33554432 bytes, then CSRF_TOKEN: HTTP 200",
        "ok the BMC took the image: it answered main_fw_check_version, the image uploaded and not written",
        "ok the BMC reads the image as 03.90, its own firmware as 03.90",
        "done POST /cgi/oem_firmware_update.cgi preserve_config=1&preserve_sdr=1&preserve_ssl=1: HTTP 200",
        "ok the flash started, Preserve Configuration, Preserve SDR and Preserve SSL all kept",
        "ok the flash is done: its progress read 100 %",
        "ok the BMC runs 3.90 (GET /redfish/v1/Managers/1: HTTP 200)",
        "ok the BMC signs in with the login it had: its users kept (POST /cgi/login.cgi)",
        &format!(
            "ok /novnc/include/keyboard.js is the image's, SHA-256 {} (GET /novnc/include/keyboard.js: HTTP 200)",
            sha256(testing::keyboard_patched().as_bytes())
        ),
        "ok man_ikvm_html5_bootstrap is the image's, its 1 tag(s) filled in (GET /cgi/url_redirect.cgi?url_name=man_ikvm_html5_bootstrap: HTTP 200)",
        "The BMC runs TEST_ikvm-fix.bin now, and checks out",
    ] {
        assert!(lines.iter().any(|said| said == line), "{line:?} in {lines:#?}");
    }
    assert!(
        lines
            .iter()
            .any(|line| line.starts_with("done POST /cgi/upgrade_process.cgi fwtype=0: HTTP 200, the flash at 50 %")),
        "{lines:#?}"
    );
    assert!(lines.iter().any(|line| line.starts_with("ok the BMC is restarting: it stopped answering")), "{lines:#?}");
    assert!(lines.iter().any(|line| line.starts_with("ok the BMC answers again, ")), "{lines:#?}");
    says_no_secret(&lines);
}

/// What the BMC is left with where the update isn't begun: no upload, and no flash.
fn nothing_uploaded(bmc: &StandIn, lines: &[String]) {
    let asked = asked(&bmc.calls());
    for update in ["topmenu_fw_update", "main_fw_upload", "oem_firmware_upload.cgi", "oem_firmware_update.cgi"] {
        assert!(asked.iter().all(|call| !call.contains(update)), "{update}: {asked:#?} {lines:#?}");
    }
    says_no_secret(lines);
}

/// A restart in the middle of another's update would leave the BMC half a system.
#[tokio::test]
async fn a_bmc_another_is_updating_is_neither_restarted_nor_flashed() {
    let bmc = StandIn::start(Upload::Takes, After::ComesBack).await;
    bmc.state.lock().unwrap().locked = true;
    let dir = tempfile::tempdir().unwrap();
    let image = build_in(dir.path());
    let (lines, log) = collected();
    assert!(!flash::write(&bmc.login(), &image, &built().firmware, &QUICK, &log).await.unwrap());
    let lines = lines.lock().unwrap().clone();
    nothing_uploaded(&bmc, &lines);
    let asked = asked(&bmc.calls());
    assert!(asked.iter().all(|call| !call.contains("BMCReset.cgi") && !call.contains("main_bmcreset")), "{asked:#?}");
    assert!(asked.last().unwrap().starts_with("GET /cgi/logout.cgi"), "{asked:#?}");
    assert!(
        lines.iter().any(|line| line
            == "NOT OK the BMC's update lock is taken: another update is under way (main_fw_update's \"occupied\")"),
        "{lines:#?}"
    );
    assert_eq!(lines.last().unwrap(), "Nothing was written, and the BMC wasn't restarted");
}

/// One whose remote console has been used may be too short of memory for an update: it isn't begun but on a BMC known to
/// have restarted.
/// One only slow to answer for a while goes away and comes back too, and still knows the session from before.
#[tokio::test]
async fn a_bmc_that_doesnt_restart_before_the_update_or_doesnt_come_back_isnt_flashed() {
    let dir = tempfile::tempdir().unwrap();
    let image = build_in(dir.path());
    let timing = Timing { away_within: Duration::from_millis(500), ..QUICK };
    let locked = "Nothing was written. The update lock was this session's, which the BMC's restart frees";
    for (resets, said, left) in [
        (Resets::Not, "NOT OK the BMC still answers 0.5 s after its reset: it hasn't restarted", locked),
        (
            Resets::Refused,
            "NOT OK the BMC isn't restarted, so nothing is flashed: the BMC answered /cgi/BMCReset.cgi with HTTP 403 Forbidden: not restarted",
            locked,
        ),
        (
            Resets::Slow,
            "NOT OK the BMC still knows the session from before its reset: it was slow to answer, and hasn't restarted",
            locked,
        ),
        (
            Resets::Broken,
            "NOT OK whether the BMC has restarted can't be told: the BMC answered main_fw_update with HTTP 500 Internal Server Error",
            locked,
        ),
        (
            Resets::NeverBack,
            "NOT OK the BMC didn't come back within 1.5 s of going away",
            "Nothing was written: the update wasn't begun",
        ),
    ] {
        let bmc = StandIn::resetting(Upload::Takes, After::ComesBack, Starts::Answered, resets).await;
        let (lines, log) = collected();
        assert!(!flash::write(&bmc.login(), &image, &built().firmware, &timing, &log).await.unwrap(), "{resets:?}");
        let lines = lines.lock().unwrap().clone();
        nothing_uploaded(&bmc, &lines);
        assert!(lines.iter().any(|line| line == said), "{resets:?}: {lines:#?}");
        assert!(lines.last().unwrap().starts_with(left), "{resets:?}: {lines:#?}");
    }
}

/// The restart stops the very program that answers for it: what the BMC does next says whether it restarted. The web
/// server's error for the op.cgi before it says nothing, and the restart is asked for all the same.
#[tokio::test]
async fn a_reset_answered_with_the_web_servers_error_is_a_restart_begun() {
    let bmc = StandIn::resetting(Upload::Takes, After::ComesBack, Starts::Answered, Resets::CutShort).await;
    let dir = tempfile::tempdir().unwrap();
    let image = build_in(dir.path());
    let (lines, log) = collected();
    let flashed = flash::write(&bmc.login(), &image, &built().firmware, &QUICK, &log).await.unwrap();
    let lines = lines.lock().unwrap().clone();
    assert!(flashed, "{lines:#?}");
    assert_eq!(bmc.state.lock().unwrap().took_fresh, Some(true), "{lines:#?}");
    assert!(
        lines.iter().any(|line| line.starts_with(
            "done POST /cgi/BMCReset.cgi, its \"Unit Reset\", before the update: its answer cut short (HTTP 500"
        )),
        "{lines:#?}"
    );
}

/// The BMC erases the system it runs from. Its own page opens the progress page 1 s after the flash's start, answered or
/// not, while everything its web server needs is still there; a first connection a minute into the erase crashed one.
#[tokio::test]
async fn the_progress_page_is_opened_soon_after_the_start_though_the_start_isnt_answered() {
    assert_eq!(Timing::BMC.start_within, Duration::from_secs(1), "main_fw_check_version's own setTimeout");
    assert_eq!(Timing::BMC.progress_every, Duration::from_secs(3), "main_fw_upgrade's own setInterval");

    let bmc = StandIn::starting(Upload::Takes, After::ComesBack, Starts::Unanswered).await;
    let dir = tempfile::tempdir().unwrap();
    let image = build_in(dir.path());
    let (lines, log) = collected();
    let timing = Timing { start_within: Duration::from_millis(300), ..QUICK };
    let flashed = flash::write(&bmc.login(), &image, &built().firmware, &timing, &log).await.unwrap();
    let lines = lines.lock().unwrap().clone();
    assert!(flashed, "{lines:#?}");

    let calls = bmc.calls();
    let at = |target: &str| {
        calls.iter().find(|call| call.target.contains(target)).unwrap_or_else(|| panic!("{target}: {lines:#?}")).at
    };
    let start = at("oem_firmware_update.cgi");
    // Generous, for a loaded machine: what must not come back is the wait of a minute.
    for next in ["url_name=main_fw_upgrade", "upgrade_process.cgi"] {
        let after = at(next).saturating_duration_since(start);
        assert!(after < Duration::from_secs(20), "{next} asked {after:?} after the start");
    }
    assert!(
        lines.iter().any(|line| line
            == "note: the flash's start isn't answered within 0.3 s: on to its progress, as its page goes on"),
        "{lines:#?}"
    );
    says_no_secret(&lines);
}

/// Never "nothing was written" of a flash that may be running: only its progress says whether it does.
#[tokio::test]
async fn a_flash_whose_start_is_answered_with_an_error_is_followed_all_the_same() {
    let bmc = StandIn::starting(Upload::Takes, After::ComesBack, Starts::Failed).await;
    let dir = tempfile::tempdir().unwrap();
    let image = build_in(dir.path());
    let (lines, log) = collected();
    let flashed = flash::write(&bmc.login(), &image, &built().firmware, &QUICK, &log).await.unwrap();
    let lines = lines.lock().unwrap().clone();
    assert!(flashed, "{lines:#?}");
    for line in [
        "done POST /cgi/oem_firmware_update.cgi preserve_config=1&preserve_sdr=1&preserve_ssl=1: HTTP 500",
        "note: the flash's start was answered with an error: its progress says whether it started",
        "ok the flash is done: its progress read 100 %",
    ] {
        assert!(lines.iter().any(|said| said == line), "{line:?} in {lines:#?}");
    }
    assert!(!lines.iter().any(|line| line.starts_with("Nothing was written")), "{lines:#?}");
}

#[tokio::test]
async fn a_start_refused_after_the_progress_page_is_opened_is_said_with_nothing_flashed() {
    let bmc = StandIn::starting(Upload::Takes, After::ComesBack, Starts::RefusedLate).await;
    let dir = tempfile::tempdir().unwrap();
    let image = build_in(dir.path());
    let (lines, log) = collected();
    let timing = Timing { start_within: Duration::from_millis(50), ..QUICK };
    assert!(!flash::write(&bmc.login(), &image, &built().firmware, &timing, &log).await.unwrap());
    let lines = lines.lock().unwrap().clone();
    assert!(bmc.state.lock().unwrap().flashing.is_none());
    assert!(
        lines.iter().any(|line| line
            == "NOT OK the BMC didn't start the flash: it answered with main_fw_reset, its page that restarts it, as for no image uploaded"),
        "{lines:#?}"
    );
    assert!(lines.last().unwrap().starts_with("Nothing was written."), "{lines:#?}");
}

#[tokio::test]
async fn a_refused_image_stops_with_nothing_flashed() {
    let bmc = StandIn::start(Upload::Refuses(CHK4), After::ComesBack).await;
    let dir = tempfile::tempdir().unwrap();
    let image = build_in(dir.path());
    let (lines, log) = collected();
    assert!(!flash::write(&bmc.login(), &image, &built().firmware, &QUICK, &log).await.unwrap());
    let lines = lines.lock().unwrap().clone();
    let asked = asked(&bmc.calls());
    let upload = asked.iter().position(|call| call == "POST /cgi/oem_firmware_upload.cgi").expect("the upload");
    assert!(
        asked[upload + 1].starts_with("GET /cgi/logout.cgi"),
        "signed out after the refusal, as its page signs out: {asked:#?}"
    );
    assert_eq!(asked.len(), upload + 2, "nothing after it: {asked:#?}");
    assert!(
        asked.iter().all(|call| !call.contains("oem_firmware_update.cgi") && !call.contains("upgrade_process.cgi")),
        "{asked:#?}"
    );
    assert!(bmc.state.lock().unwrap().flashing.is_none());
    for line in [
        "NOT OK the BMC refused the image, answering fw_upload_chk4: \"Update package verification failed!\" (its CGI: \"signature verification failed on this fw image\")",
        "done GET /cgi/logout.cgi: signed out, as the update's refusals sign out",
    ] {
        assert!(lines.iter().any(|said| said == line), "{line:?} in {lines:#?}");
    }
    assert!(
        lines
            .last()
            .unwrap()
            .starts_with("Nothing was written. The BMC is in update mode, its iKVM and other services stopped"),
        "{lines:#?}"
    );
    says_no_secret(&lines);
}

/// 255 isn't a flash that is done, though Supermicro's page takes any number from 100 on for one.
#[tokio::test]
async fn a_flash_the_bmc_refuses_is_said_with_nothing_erased_and_its_restart_waited_for() {
    let bmc = StandIn::start(Upload::Takes, After::Refuses).await;
    let dir = tempfile::tempdir().unwrap();
    let image = build_in(dir.path());
    let (lines, log) = collected();
    assert!(!flash::write(&bmc.login(), &image, &built().firmware, &QUICK, &log).await.unwrap());
    let lines = lines.lock().unwrap().clone();
    assert!(!lines.iter().any(|line| line.contains("the flash is done")), "{lines:#?}");
    let refused = lines.iter().position(|line| {
        line == "NOT OK the BMC gives its flash's progress as 255: that is how it says that its update failed. A BMC that already runs this tool's firmware says it when it can't hold the system it runs in memory: then it has erased nothing, and restarts by itself onto what it ran before, which frees its memory. Once it is back, run this again"
    });
    let after = &lines[refused.unwrap_or_else(|| panic!("{lines:#?}")) + 1..];
    assert!(after.last().unwrap().starts_with("ok the BMC answers again"), "{after:#?}");
    assert!(!after.iter().any(|line| line.contains("Recovery")), "{after:#?}");
    assert_eq!(bmc.state.lock().unwrap().restarts, 2, "before the update, and after its refusal");
}

#[tokio::test]
async fn a_bmc_that_doesnt_come_back_yields_the_recovery_steps() {
    let bmc = StandIn::start(Upload::Takes, After::NeverBack).await;
    let dir = tempfile::tempdir().unwrap();
    let image = build_in(dir.path());
    let (lines, log) = collected();
    assert!(!flash::write(&bmc.login(), &image, &built().firmware, &QUICK, &log).await.unwrap());
    let lines = lines.lock().unwrap().clone();
    assert!(lines.iter().any(|line| line == "ok the flash is done: its progress read 100 %"), "{lines:#?}");
    assert!(
        lines.iter().any(|line| line == "NOT OK the BMC didn't come back within 1.5 s of going away"),
        "{lines:#?}"
    );
    let recovery = lines.last().unwrap();
    for step in [
        "Recovery, as the README's \"The way back\" gives it:",
        "1. Wait 5 minutes more, then take the server's power away and back",
        "flash Supermicro's original 3.90 back the same way: `x10-ikvm-fix flash --image TEST.bin --bmc https://BMC --user USER --write`",
        "3. If it doesn't come back, the update was cut short, and once its power has been away the BMC's boot loader waits for a firmware",
        "Supermicro's AwUpdate from the same zip (AlUpdate on Linux) gives it one: `AwUpdate.exe -f TEST.bin -i kcs -r y`",
        "4. The last resort: an SPI programmer on the BMC's flash chip (a Macronix MX25L25635E on the X10DRG-Q)",
    ] {
        assert!(recovery.contains(step), "{step:?} in {recovery}");
    }
    assert!(recovery.contains(built().firmware.bin_sha256));
    assert!(
        !asked(&bmc.calls()).iter().any(|call| call.starts_with("GET /cgi/url_redirect.cgi?url_name=man_ikvm")),
        "nothing checked of a BMC that isn't back"
    );
}

#[tokio::test]
async fn what_the_bmc_serves_after_the_flash_other_than_the_image_is_reported() {
    let bmc = StandIn::start(Upload::Takes, After::Unwritten).await;
    let dir = tempfile::tempdir().unwrap();
    let image = build_in(dir.path());
    let (lines, log) = collected();
    assert!(!flash::write(&bmc.login(), &image, &built().firmware, &QUICK, &log).await.unwrap());
    let lines = lines.lock().unwrap().clone();
    let original = sha256(testing::KEYBOARD.as_bytes());
    let patched = sha256(testing::keyboard_patched().as_bytes());
    for line in [
        "NOT OK the BMC runs 3.89 (GET /redfish/v1/Managers/1: HTTP 200)",
        "NOT OK man_ikvm_html5_bootstrap isn't the image's (GET /cgi/url_redirect.cgi?url_name=man_ikvm_html5_bootstrap: HTTP 200, ",
        &format!(
            "NOT OK /novnc/include/keyboard.js isn't the image's: GET /novnc/include/keyboard.js: HTTP 200, SHA-256 {original}, not {patched}"
        ),
        "The BMC doesn't check out: see NOT OK above",
    ] {
        assert!(lines.iter().any(|said| said.starts_with(line)), "{line:?} in {lines:#?}");
    }
    assert!(
        lines
            .iter()
            .any(|line| line == "ok the BMC signs in with the login it had: its users kept (POST /cgi/login.cgi)")
    );
}

#[test]
fn the_plan_names_each_request_and_the_check_after() {
    let dir = tempfile::tempdir().unwrap();
    let path = build_in(dir.path());
    let image = checked(&path, &built().firmware).unwrap();
    let steps = plan(&image, "https://192.0.2.10", &Timing::BMC);
    assert_eq!(steps.len(), 9);
    assert!(steps[0].starts_with("0. the restart first: "), "{}", steps[0]);
    assert!(steps[5].ends_with("; on after 1 s, answered or not, as its page goes on"), "{}", steps[5]);
    assert!(steps[7].contains("GET https://192.0.2.10/ on a new connection every 10 s"), "{}", steps[7]);
    assert_eq!(
        steps[8],
        "8. the check, after 60 s: GET /redfish/v1/Managers/1, FirmwareVersion 3.90; POST /cgi/login.cgi, the same login; GET /cgi/url_redirect.cgi?url_name=man_ikvm_html5_bootstrap; GET /novnc/include/keyboard.js, each the image's by its SHA-256; the certificate served the one served before; GET /cgi/logout.cgi"
    );
}
