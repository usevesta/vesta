//! The virtual on/off light, on `[::1]:5540`, loopback only, no mDNS.
#![forbid(unsafe_code)]

use std::process::ExitCode;

fn main() -> ExitCode {
    env_logger::init_from_env(env_logger::Env::default().filter_or("RUST_LOG", "info"));
    match matter_light_proof::run_big(matter_light_proof::light::run) {
        Ok(Ok(())) => ExitCode::SUCCESS,
        Ok(Err(e)) => {
            eprintln!("virtual light: stopped: {e:?}");
            ExitCode::FAILURE
        }
        Err(e) => {
            eprintln!("virtual light: {e}");
            ExitCode::FAILURE
        }
    }
}
