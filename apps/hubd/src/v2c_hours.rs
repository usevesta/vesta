//! `vesta-hubd v2c-hours`: a supervised check of a V2C charger's charging
//! hours against V2C's cloud, for the live test (the driver's README, "The
//! live check"). The check itself lives in the driver
//! (`vesta_driver_v2c::hours_check`, so the cloud's closed list of requests
//! stays inside it); this is the terminal around it.
//!
//! ```sh
//! vesta-hubd v2c-hours --config config.json                         # the reading: changes nothing
//! vesta-hubd v2c-hours --config config.json --save-shape shape.json # and the answer's shape
//! vesta-hubd v2c-hours --config config.json --watch [--every 30] [--times 20]
//! vesta-hubd v2c-hours --config config.json --write-experiment [--wait 120]
//! ```
//!
//! The key is read from the hub's config file only: never from the command
//! line, so it stays out of the shell's history and the process list.
//! Ctrl-C stops at the next step (a request already sent is finished
//! first); a second Ctrl-C stops at once. Exit status: 0 done, 1 stopped
//! with nothing left changed, 2 something is or may be left changed on the
//! charger (the tool said what and how to set it right).

use std::io::Write;
use std::path::PathBuf;

use anyhow::Context;
use tokio::sync::oneshot;
use vesta_core::async_trait;
use vesta_drivers::v2c::hours_check::{
    self as check, ExperimentPlan, Mode, Options, Outcome, Stop, WatchPlan,
};

#[derive(Debug, clap::Args)]
pub struct V2cHours {
    /// The hub's config file, with the charger's address and its
    /// `cloud_api_key` (for a home kept with `--home DIR`: DIR/config.json).
    /// The key is only ever read from there.
    #[arg(long, value_name = "PATH")]
    pub config: PathBuf,
    /// The charger's device id in the config, when the home has more than
    /// one charger.
    #[arg(long, value_name = "ID")]
    pub device: Option<String>,
    /// Also save the shape of the cloud's answer to this new file: every
    /// value replaced by its type, names kept. Never overwrites a file.
    #[arg(long, value_name = "FILE")]
    pub save_shape: Option<PathBuf>,
    /// After the reading, read the cloud's copy again and again, to see how
    /// quickly hours changed in V2C's app show there. Writes nothing.
    #[arg(long, conflicts_with = "write_experiment")]
    pub watch: bool,
    /// Seconds between two reads of the watch (10 to 600).
    #[arg(long, value_name = "SECONDS", default_value_t = 30, requires = "watch")]
    pub every: u64,
    /// How many reads the watch spends, of the 1000 a day (1 to 120).
    #[arg(long, value_name = "N", default_value_t = 20, requires = "watch")]
    pub times: u32,
    /// After the reading, the write experiment: how the cloud numbers the
    /// timers and how quickly its copy shows a write. Shows exactly what it
    /// will write and asks you to type a word before writing anything.
    #[arg(long)]
    pub write_experiment: bool,
    /// How long the experiment reads the cloud's copy after each write
    /// (10 to 600 seconds).
    #[arg(
        long,
        value_name = "SECONDS",
        default_value_t = check::DEFAULT_WAIT_S,
        requires = "write_experiment"
    )]
    pub wait: u64,
}

impl V2cHours {
    pub fn options(&self) -> anyhow::Result<Options> {
        let mode = if self.watch {
            Mode::Watch(WatchPlan::new(self.every, self.times).map_err(anyhow::Error::msg)?)
        } else if self.write_experiment {
            Mode::WriteExperiment(ExperimentPlan::new(self.wait).map_err(anyhow::Error::msg)?)
        } else {
            Mode::Read
        };
        Ok(Options {
            mode,
            save_shape: self.save_shape.clone(),
        })
    }
}

/// The person at the terminal.
struct Terminal;

#[async_trait]
impl check::Console for Terminal {
    fn say(&mut self, line: &str) {
        println!("{line}");
    }

    async fn ask(&mut self, question: &str) -> Option<String> {
        print!("{question} ");
        let _ = std::io::stdout().flush();
        let (answer, answered) = oneshot::channel();
        // A thread of its own: reading the terminal cannot be cancelled,
        // and must not keep the tool from ending after a Ctrl-C.
        std::thread::Builder::new()
            .name("answer".to_owned())
            .spawn(move || {
                let mut line = String::new();
                let read = std::io::stdin().read_line(&mut line);
                let _ = answer.send(match read {
                    Ok(0) | Err(_) => None,
                    Ok(_) => Some(line),
                });
            })
            .ok()?;
        answered.await.ok().flatten()
    }
}

pub async fn run(args: &V2cHours) -> anyhow::Result<()> {
    let options = args.options()?;
    let config = std::fs::read_to_string(&args.config)
        .with_context(|| format!("could not read {}", args.config.display()))?;
    let stop = Stop::new();
    let button = stop.clone();
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_err() {
            return;
        }
        button.press();
        eprintln!("\nStopping at the next step (a request already sent is finished first)…");
        if tokio::signal::ctrl_c().await.is_ok() {
            eprintln!(
                "\nStopped at once. If the write experiment had written something, check the \
                 hours in V2C's app: the hours before it are printed above."
            );
            let _ = std::io::stdout().flush();
            std::process::exit(130);
        }
    });
    let report = check::run(
        &config,
        args.device.as_deref(),
        &options,
        &mut Terminal,
        stop,
    )
    .await;
    let _ = std::io::stdout().flush();
    // The tool's own last line stays the last thing on screen.
    match report.outcome {
        Outcome::Done => Ok(()),
        Outcome::Stopped => std::process::exit(1),
        Outcome::PutRightByHand => std::process::exit(2),
    }
}
