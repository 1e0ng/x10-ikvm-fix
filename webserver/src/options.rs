//! What the server is called with, by the BMC's `/etc/init.d/httpd`, which knows lighttpd's options alone.

use std::path::PathBuf;

pub struct Options {
    pub config: PathBuf,
    pub test: bool,
    pub foreground: bool,
}

/// `args`, without the program's own name.
pub fn options(mut args: impl Iterator<Item = String>) -> Result<Options, String> {
    let (mut config, mut test, mut foreground) = (None, false, false);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-t" => test = true,
            "-D" => foreground = true,
            "-f" => config = Some(args.next().ok_or("-f needs the configuration's file")?.into()),
            // lighttpd's folder of modules: this server has none to load.
            "-m" => drop(args.next().ok_or("-m needs a folder")?),
            other => return Err(format!("{other}: not an option of this server (-t, -D, -f FILE, -m FOLDER)")),
        }
    }
    Ok(Options { config: config.ok_or("-f FILE says which configuration")?, test, foreground })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_script_s_two_calls_are_understood() {
        let read = |line: &str| options(line.split(' ').map(String::from));
        let test = read("-t -f /usr/local/httpd/lighttpd.conf").unwrap();
        assert!(test.test && !test.foreground);
        let start = read("-f /usr/local/httpd/lighttpd.conf -m lib/").unwrap();
        assert!(!start.test && start.config.as_os_str() == "/usr/local/httpd/lighttpd.conf");
        for wrong in ["-t", "-f", "-f a -x", "a"] {
            assert!(read(wrong).is_err(), "{wrong}");
        }
    }
}
