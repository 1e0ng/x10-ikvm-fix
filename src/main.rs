//! `x10-ikvm-fix`: the iKVM/HTML5 console of Supermicro's X10 BMCs on ATEN's 3.90, fixed in your own copy of
//! Supermicro's image (`check`, `build`), tried in front of the real BMC with nothing flashed (`preview`), and flashed
//! as the BMC's own Firmware Update page does it (`flash`). README.md says how, and what it was tested on.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use x10_ikvm_fix::bmc::Login;
use x10_ikvm_fix::flash::{self, Timing};
use x10_ikvm_fix::image::Image;
use x10_ikvm_fix::patch::{self, X10_390};
use x10_ikvm_fix::preview::{self, Log, Upstream};
use x10_ikvm_fix::tls::{self, Address, Trust};
use x10_ikvm_fix::{commands, live};

#[derive(Parser)]
#[command(
    version,
    about = "Fixes the iKVM/HTML5 console of Supermicro X10 BMCs on ATEN's firmware 3.90: keys by their place on the keyboard, and a picture that fits, on a phone too"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

/// The BMC to talk to, and whom to take for it.
#[derive(clap::Args)]
struct Target {
    /// The BMC's web interface: https://HOST or https://HOST:PORT.
    #[arg(long, value_name = "URL")]
    bmc: String,
    /// Trust only the certificate whose SHA-256 this is (64 hex digits, colons or not), as `cert` prints it: for a BMC's
    /// own self-signed certificate. Without it, the system's trust decides, as a browser's would.
    #[arg(long, value_name = "SHA256")]
    cert_sha256: Option<String>,
}

impl Target {
    fn trust(&self) -> Result<Trust> {
        match &self.cert_sha256 {
            Some(sha) => Trust::pinned(sha),
            None => Ok(Trust::System),
        }
    }
}

#[derive(Subcommand)]
enum Command {
    /// Reads Supermicro's zip, or the image in it, and checks it whole: its layout, every CRC-32, a repack with no change
    /// the same bytes, and the patch applying, its five diffs, its change of a library and its web server. Writes
    /// nothing unless --extract; sends nothing anywhere.
    Check {
        /// REDFISH_X10_390_20200717_unsigned.zip, or the .bin in it.
        file: PathBuf,
        /// A directory of files saved from the BMC, by the paths it serves them at, to compare with the image's.
        #[arg(long, value_name = "DIR")]
        served: Option<PathBuf>,
        /// Writes the image's own copies of the seven files the patch changes under DIR.
        #[arg(long, value_name = "DIR")]
        extract: Option<PathBuf>,
    },
    /// Builds the patched image and its report under --out, refused for any firmware but 3.90. Sends nothing anywhere.
    Build {
        /// REDFISH_X10_390_20200717_unsigned.zip, or the .bin in it.
        file: PathBuf,
        #[arg(long, value_name = "DIR")]
        out: PathBuf,
    },
    /// Puts the patched console in front of the real BMC, nothing flashed: a proxy on --listen that serves the patched
    /// files, made from --firmware, in place of the BMC's own, each only where the BMC's is 3.90's, or an earlier
    /// version's of this tool.
    Preview {
        /// REDFISH_X10_390_20200717_unsigned.zip, or the .bin in it: the patched files are made from it.
        #[arg(long, value_name = "FILE")]
        firmware: PathBuf,
        #[command(flatten)]
        target: Target,
        /// Where the proxy listens. Plain HTTP: keep it on this computer unless your network is your own.
        #[arg(long, value_name = "ADDRESS:PORT", default_value = preview::LISTEN)]
        listen: SocketAddr,
        /// How long it runs: 45s, 90m or 2h, 8h at most.
        #[arg(long = "for", value_name = "DURATION", default_value = "8h")]
        lasting: String,
    },
    /// Flashes --image onto the BMC as its own Maintenance > Firmware Update page does, keeping its configuration, SDR
    /// and SSL certificate, then checks the result. Without --write, a dry run: the image checked, the BMC's version
    /// read, each step said, nothing written. The password comes from BMC_PASSWORD, or is asked for.
    Flash {
        /// A build's .bin, its report (.txt) beside it, or Supermicro's own .bin to flash 3.90 back.
        #[arg(long, value_name = "FILE")]
        image: PathBuf,
        #[command(flatten)]
        target: Target,
        /// The BMC's user, an administrator.
        #[arg(long)]
        user: String,
        /// Flashes. Without it, nothing is written.
        #[arg(long)]
        write: bool,
    },
    /// Prints the SHA-256 of the certificate the BMC serves, read without trusting it, to compare with your browser's
    /// view of it and pin with --cert-sha256; and whether this system trusts it.
    Cert {
        /// The BMC's web interface: https://HOST or https://HOST:PORT.
        #[arg(long, value_name = "URL")]
        bmc: String,
    },
}

fn main() -> ExitCode {
    match run(Cli::parse().command) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(error) => {
            eprintln!("error: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn runtime() -> Result<tokio::runtime::Runtime> {
    Ok(tokio::runtime::Builder::new_multi_thread().enable_all().build()?)
}

fn run(command: Command) -> Result<bool> {
    match command {
        Command::Check { file, served, extract } => {
            let (ok, said) = commands::check(&file, served.as_deref(), extract.as_deref(), &X10_390)?;
            print!("{said}");
            Ok(ok)
        }
        Command::Build { file, out } => {
            let (built, said) = commands::build(&file, &out, &X10_390)?;
            print!("{said}");
            Ok(built)
        }
        Command::Preview { firmware, target, listen, lasting } => {
            let lasting = preview::parse_for(&lasting)?;
            let bytes = std::fs::read(&firmware).with_context(|| format!("reading {}", firmware.display()))?;
            let loaded = patch::load(&bytes, &X10_390)?;
            loaded.said.iter().for_each(|line| println!("{line}"));
            if !loaded.known {
                bail!("{} isn't Supermicro's 3.90, which the patch is for alone", firmware.display());
            }
            let image = Image::parse(&loaded.image)?;
            let prepared = live::prepare(&image, &X10_390)?;
            let trust = target.trust()?;
            let upstream = Upstream::bmc(&target.bmc, trust.config()?)?;
            let said = runtime()?.block_on(preview::run(listen, lasting, upstream, prepared, &trust.said()))?;
            print!("{said}");
            Ok(true)
        }
        Command::Flash { image, target, user, write } => {
            let address = Address::parse(&target.bmc)?;
            if !address.https {
                bail!("--bmc {}: the BMC's https:// address; the password never goes over plain HTTP", target.bmc);
            }
            let password = match std::env::var("BMC_PASSWORD") {
                Ok(password) => password,
                Err(std::env::VarError::NotPresent) => {
                    rpassword::prompt_password(format!("{user}'s password at {}: ", address.origin()))?
                }
                Err(error) => bail!("BMC_PASSWORD: {error}"),
            };
            let login = Login::new(&address.origin(), &user, &password, target.trust()?.config()?);
            let log: Log = Arc::new(|line| println!("{line}"));
            let runtime = runtime()?;
            if write {
                runtime.block_on(flash::write(&login, &image, &X10_390, &Timing::BMC, &log))
            } else {
                runtime.block_on(flash::dry_run(&login, &image, &X10_390, &Timing::BMC, &log))
            }
        }
        Command::Cert { bmc } => {
            let origin = Address::parse(&bmc)?.origin();
            let runtime = runtime()?;
            let der = runtime.block_on(tls::served(&origin, tls::any()))?;
            println!("The BMC at {origin} serves a certificate whose SHA-256 is");
            println!("  {}", tls::fingerprint(&der));
            match runtime.block_on(tls::served(&origin, Trust::System.config()?)) {
                Ok(_) => println!("This system trusts it for that name: --cert-sha256 isn't needed."),
                Err(error) => {
                    println!("This system doesn't trust it ({error:#}).");
                    println!(
                        "If that is your BMC's own certificate, as its web page's certificate viewer in your browser shows it, pin it with"
                    );
                    println!("  --cert-sha256 {}", tls::fingerprint(&der));
                }
            }
            Ok(true)
        }
    }
}
