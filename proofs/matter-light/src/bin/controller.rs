//! The controller: commissions the virtual light into a fabric of its own over
//! IP, switches it on and off, and reads its state back.
//!
//! `controller [PASSCODE] [ADDR]`, by default `20202021 [::1]:5540`. Only
//! loopback addresses are accepted: this proof never touches a network.
#![forbid(unsafe_code)]

use std::net::SocketAddrV6;
use std::process::ExitCode;

fn main() -> ExitCode {
    env_logger::init_from_env(env_logger::Env::default().filter_or("RUST_LOG", "info"));

    let mut args = std::env::args().skip(1);
    let passcode = match args.next().map(|s| s.parse::<u32>()) {
        None => matter_light_proof::PASSCODE,
        Some(Ok(p)) => p,
        Some(Err(e)) => {
            eprintln!("controller: the passcode is a number: {e}");
            return ExitCode::FAILURE;
        }
    };
    let light = match args.next().map(|s| s.parse::<SocketAddrV6>()) {
        None => matter_light_proof::LIGHT_ADDR,
        Some(Ok(a)) if a.ip().is_loopback() => a,
        Some(Ok(a)) => {
            eprintln!("controller: {a} is not a loopback address; this proof stays on the machine");
            return ExitCode::FAILURE;
        }
        Some(Err(e)) => {
            eprintln!("controller: the address is like [::1]:5540: {e}");
            return ExitCode::FAILURE;
        }
    };

    match matter_light_proof::run_big(move || matter_light_proof::controller::run(light, passcode))
    {
        Ok(Ok(outcome)) => {
            for (when, on) in &outcome.readings {
                println!("OnOff {when}: {}", if *on { "on" } else { "off" });
            }
            let expected = [false, true, false];
            let got: Vec<bool> = outcome.readings.iter().map(|(_, on)| *on).collect();
            if got == expected {
                println!(
                    "PROOF OK: light commissioned as node {:#x} (our fabric is slot {} on it), switched on and off, state read back",
                    outcome.light_node_id, outcome.fabric_index_on_light
                );
                ExitCode::SUCCESS
            } else {
                println!("PROOF FAILED: expected {expected:?}, read {got:?}");
                ExitCode::FAILURE
            }
        }
        Ok(Err(e)) => {
            eprintln!("PROOF FAILED: {e:?}");
            ExitCode::FAILURE
        }
        Err(e) => {
            eprintln!("PROOF FAILED: {e}");
            ExitCode::FAILURE
        }
    }
}
