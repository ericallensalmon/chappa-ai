//! Run Windows Hello's key-API flow on this machine and print what came
//! back: the attestation status, the buffer sizes, every parsed field and
//! check, and the verdict. Public values only.
//!
//! ```text
//! cargo run -p person-gate --example hello_diagnose -- [--keep] [--no-sign] [--save <file>]
//! ```
//!
//! `--keep`: leave the test key in place (it is deleted by default).
//! `--no-sign`: skip the second Hello prompt that checks a test signature.
//! `--save <file>`: write the raw attestation and certificate chain buffers
//! and the key's public key (base64url, JSON) to `<file>`.

#[cfg(windows)]
fn main() {
    let mut keep = false;
    let mut sign = true;
    let mut save: Option<std::path::PathBuf> = None;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--keep" => keep = true,
            "--no-sign" => sign = false,
            "--save" => match args.next() {
                Some(p) => save = Some(p.into()),
                None => {
                    eprintln!("--save needs a file name");
                    std::process::exit(2);
                }
            },
            other => {
                eprintln!("unknown argument {other}; use [--keep] [--no-sign] [--save <file>]");
                std::process::exit(2);
            }
        }
    }
    let (ok, report) = person_gate::windows_hello::diagnose(keep, sign, save.as_deref());
    print!("{report}");
    std::process::exit(if ok { 0 } else { 1 });
}

#[cfg(not(windows))]
fn main() {
    eprintln!("this diagnosis runs on Windows only");
    std::process::exit(2);
}
