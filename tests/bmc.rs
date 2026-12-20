//! The BMC's web interface as its pages use it (src/bmc.rs): the CSRF token each page gives, what its scripts post,
//! the XML it answers with, the form a file is posted in, and a login that never shows its password.

use x10_ikvm_fix::bmc::{Login, ajax_body, csrf_of, element, encode_uri_component, file_form};
use x10_ikvm_fix::tls;

/// The end of a page as the BMC serves it: the CSRF script its CGI adds.
const PAGE_END: &str = "<script>SmcCsrfInsert (\"CSRF_TOKEN\", \"dGVzdC1jc3JmLXRva2VuLTAxMjM0NTY3ODlhYmNkZWY\");</script>\n</body>\n</html>\n";

#[test]
fn each_page_gives_one_csrf_token() {
    assert_eq!(csrf_of(PAGE_END).unwrap(), "dGVzdC1jc3JmLXRva2VuLTAxMjM0NTY3ODlhYmNkZWY");
    let with_definition =
        format!("function SmcCsrfInsert (name, token)\n{{\n    _doCsrfInsert (name, token);\n}}\n{PAGE_END}");
    assert_eq!(
        csrf_of(&with_definition).unwrap(),
        "dGVzdC1jc3JmLXRva2VuLTAxMjM0NTY3ODlhYmNkZWY",
        "the function's own definition isn't a token"
    );
    // A page for a session that has ended: the login page's script, no token.
    let ended = "<body onload= 'logout_alert()'>\n</body>";
    assert_eq!(
        format!("{:#}", csrf_of(ended).unwrap_err()),
        "the page gives no CSRF token: the BMC's session may have ended"
    );
    assert!(csrf_of(&format!("{PAGE_END}{PAGE_END}")).is_err(), "two tokens");
    assert!(csrf_of("<script>SmcCsrfInsert (\"CSRF_TOKEN\", \"\");</script>").is_err(), "an empty token");
}

#[test]
fn the_pages_scripts_post_their_parameters_as_prototype_encodes_them() {
    assert_eq!(
        ajax_body("LOCK_UPLOAD_FW.XML", 1_796_799_845),
        "LOCK_UPLOAD_FW.XML=(0%2C0)&time_stamp=Wed%20Dec%2009%202026%2007%3A04%3A05%20GMT%2B0000%20(Coordinated%20Universal%20Time)"
    );
    assert_eq!(encode_uri_component("a+b/c d~'!*()"), "a%2Bb%2Fc%20d~'!*()");
}

#[test]
fn the_bmcs_answers_are_read_as_its_pages_read_them() {
    let xml = "<?xml version=\"1.0\"?>  <IPMI>  <FW_VERSION NEW=\"0390\" OLD=\"0390\"/>  </IPMI>";
    assert_eq!(
        element(xml, "FW_VERSION").unwrap(),
        [("NEW".to_string(), "0390".to_string()), ("OLD".to_string(), "0390".to_string())]
    );
    assert!(element("<A><STATUS X=\"1\"/><STATUS X=\"2\"/></A>", "STATUS").is_err(), "one, not two");
    assert!(element("<STATUSES/>", "STATUS").is_err(), "STATUS, not a longer name");
    assert!(element("<STATUS X=1/>", "STATUS").is_err(), "an unquoted attribute");
}

#[test]
fn a_file_is_posted_as_the_pages_form_posts_it_then_the_token() {
    let body = file_form("BOUNDARY", "form1", "IMAGE.bin", b"\x00\x01bytes", "TOKEN");
    let expected = b"--BOUNDARY\r\nContent-Disposition: form-data; name=\"form1\"; filename=\"IMAGE.bin\"\r\nContent-Type: application/octet-stream\r\n\r\n\x00\x01bytes\r\n--BOUNDARY\r\nContent-Disposition: form-data; name=\"CSRF_TOKEN\"\r\n\r\nTOKEN\r\n--BOUNDARY--\r\n";
    assert_eq!(body, expected);
}

#[test]
fn a_login_never_shows_its_password() {
    let login = Login::new("https://192.0.2.10/", "ADMIN", "s3cr3t-Pa55word", tls::any());
    assert_eq!(login.url, "https://192.0.2.10", "its last / taken away");
    let shown = format!("{login:?}");
    assert!(!shown.contains("s3cr3t"), "{shown}");
    assert!(shown.contains("(not shown)"));
    assert_eq!(login.form(), [("name", "ADMIN"), ("pwd", "s3cr3t-Pa55word")]);
}
