//! CI (.github/workflows/ci.yml) checks every push and pull request: the formatting, clippy with warnings denied, and
//! the tests, with Cargo.lock as committed; on a runner that comes with Google Chrome, which tests/phone.rs needs.

#[test]
fn ci_checks_the_formatting_clippy_and_the_tests_on_every_push_and_pull_request() {
    let workflow = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/.github/workflows/ci.yml")).unwrap();
    let lines: Vec<&str> = workflow.lines().map(str::trim_end).collect();
    let on = lines.iter().position(|line| *line == "on:").expect("an `on:` section");
    assert_eq!(lines[on + 1..on + 3], ["  push:", "  pull_request:"], "{workflow}");
    let runners: Vec<&str> = lines.iter().filter_map(|line| line.trim_start().strip_prefix("runs-on: ")).collect();
    assert_eq!(runners, ["ubuntu-latest"], "{workflow}");
    let steps: Vec<&str> = lines.iter().filter_map(|line| line.trim_start().strip_prefix("- run: ")).collect();
    assert_eq!(
        steps,
        ["cargo fmt --all --check", "cargo clippy --all-targets --locked -- -D warnings", "cargo test --locked"],
        "{workflow}"
    );
}
