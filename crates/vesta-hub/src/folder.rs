//! A home kept in one folder: what `vesta-hubd --home DIR` and the app (its
//! data folder) run.
//!
//! | In the folder | What | Written |
//! |---|---|---|
//! | `config.json` | The home's name, whether it is set up, its things and rooms. Holds device keys | When first saved; owner-only (`0600` on unix) |
//! | `dashboard.json` | The screen: pages and tiles | When first saved |
//! | `scenes.json` | The household's scenes | When the first scene is saved |
//! | `state/` | What devices remember across restarts (never secrets) | By the devices |
//! | `settings-pin.json` | The settings PIN, hashed | When one is chosen; owner-only |
//! | `away.json` | "Use it away from home" and "Open doors only at home" (`away.rs`) | When an admin first changes either; owner-only |
//!
//! Those are the **home**: what the household made, [`HomeFolder::HOME_FILES`]
//! (the settings PIN aside: the household chooses it during the first run,
//! before the home is set up; and `away.json` aside, two settings like the
//! PIN, which an admin may change before the first run is over). The hub keeps **files of its own** in the same
//! folder: with `vesta-hubd --home`, the link's key, the list of phones and
//! their lock file, where the link listens (`link.json`) and how phones look
//! the home up (`lookup.key`); in the app, the remembered port
//! (`panel-port`). (A development-only marker left by `--dev --data-dir`
//! makes `vesta-hubd --home` refuse the folder outright.) None of them is the
//! home: they may be there before the first run is over, and they never
//! decide whether there is a home or whether it is set up.
//!
//! Only `config.json` decides. A folder without one is a **new home**: no
//! name, no things, an empty screen, and not set up, so the panel shows the
//! first run. Nothing of the home is written until something is saved.
//! Each file that is missing is read as a new home's (no `dashboard.json`
//! yet: an empty screen; no `scenes.json`: no scenes), and a config or
//! dashboard that is there but cannot be read or is not valid stops the
//! hub, as before: it is never replaced by a new one. A broken `scenes.json` does not stop it (the home
//! runs without scenes and the file is left alone, see
//! [`Hub::with_scenes_file`]), so it never holds up the first run.
//!
//! A `config.json` without `setup` (every one written before the first run
//! existed) is a home that is set up, and nothing in it is changed by
//! starting.
//!
//! **Before the link to phones starts in a folder**, [`HomeFolder::prepare`]
//! makes it readable by its owner only (it will hold the home's key) and
//! refuses one that `vesta-hubd --dev --data-dir` used with sign-in off.
//! `vesta-hubd --home` and the app both call it; what they do when it
//! refuses differs (`vesta-hubd` stops, the app runs the home without
//! phones).

use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use vesta_core::{Dashboard, HubConfig};

use crate::{Hub, HubOptions, JsonConfigStore, JsonFileStore, JsonPinFile, Registry, StateStorage};

/// A home kept in one folder (see the module docs).
#[derive(Debug, Clone)]
pub struct HomeFolder {
    dir: PathBuf,
    config: HubConfig,
    dashboard: Dashboard,
    /// `config.json` was there when the folder was read.
    config_found: bool,
}

impl HomeFolder {
    pub const CONFIG_FILE: &'static str = "config.json";
    pub const DASHBOARD_FILE: &'static str = "dashboard.json";
    pub const SCENES_FILE: &'static str = "scenes.json";
    pub const STATE_DIR: &'static str = "state";
    pub const SETTINGS_PIN_FILE: &'static str = "settings-pin.json";
    /// "Use it away from home" and "Open doors only at home" (`away.rs`).
    pub const AWAY_FILE: &'static str = crate::away::AWAY_FILE;
    /// What the household made: the home itself. None of them exists until
    /// something of it is saved. Everything else in the folder is the hub's
    /// own (see the module docs).
    pub const HOME_FILES: [&'static str; 4] = [
        Self::CONFIG_FILE,
        Self::DASHBOARD_FILE,
        Self::SCENES_FILE,
        Self::STATE_DIR,
    ];
    /// Left in a folder by `vesta-hubd --dev --data-dir`, where sign-in is
    /// off: any program on that machine could add phones to it, even ones
    /// that can change settings. [`HomeFolder::prepare`] refuses such a
    /// folder.
    pub const DEVELOPMENT_ONLY_FILE: &'static str = "DEVELOPMENT-ONLY";
    /// What phones are told the home is called while it has no name yet
    /// (a new home, before the first run names it).
    pub const UNNAMED_HOME: &'static str = "Home";

    /// Gets `dir` ready to hold the home's link to phones: creates it if
    /// missing, readable by its owner only (it will hold the home's key),
    /// and refuses a folder marked [`Self::DEVELOPMENT_ONLY_FILE`].
    pub fn prepare(dir: &Path) -> anyhow::Result<()> {
        create_private_dir(dir)?;
        let marked = dir
            .join(Self::DEVELOPMENT_ONLY_FILE)
            .try_exists()
            .with_context(|| format!("could not read {}", dir.display()))?;
        if marked {
            bail!(
                "{} was used by `vesta-hubd --dev`, where sign-in is off: any program on that \
                 machine could have added phones to it, even ones that can change settings. A \
                 hub with sign-in on does not trust it. Use another folder for a real home (its \
                 phones are added again there), or delete this folder",
                dir.display()
            );
        }
        Ok(())
    }

    /// Reads the home in `dir` (which need not exist yet). Missing files
    /// are a new home's; files that are there must be valid.
    pub fn load(dir: impl Into<PathBuf>) -> anyhow::Result<Self> {
        let dir = dir.into();
        let config_text = read_if_there(&dir.join(Self::CONFIG_FILE))?;
        let dashboard_text = read_if_there(&dir.join(Self::DASHBOARD_FILE))?;
        let config_found = config_text.is_some();
        let config = match config_text {
            Some(text) => HubConfig::from_json(&text)
                .with_context(|| format!("invalid {}", dir.join(Self::CONFIG_FILE).display()))?,
            None => HubConfig::new_home(),
        };
        let dashboard = match dashboard_text {
            Some(text) => Dashboard::from_json(&text)
                .with_context(|| format!("invalid {}", dir.join(Self::DASHBOARD_FILE).display()))?,
            None => Dashboard::new_home(),
        };
        Ok(Self {
            dir,
            config,
            dashboard,
            config_found,
        })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn config(&self) -> &HubConfig {
        &self.config
    }

    pub fn dashboard(&self) -> &Dashboard {
        &self.dashboard
    }

    /// What the link tells phones that join the home is called when it
    /// starts: its name, or [`Self::UNNAMED_HOME`] while it has none. (A
    /// name chosen later reaches the link from the Hub.)
    pub fn name_for_phones(&self) -> &str {
        self.config.name().unwrap_or(Self::UNNAMED_HOME)
    }

    /// Nothing of the home has been saved yet: no `config.json`. The hub's
    /// own files in the folder (its key, the phones, `link.json`, …) do not
    /// count either way.
    pub fn is_new(&self) -> bool {
        !self.config_found
    }

    /// Where its devices keep their state: `state/`.
    pub fn driver_state(&self) -> StateStorage {
        StateStorage::Dir(self.dir.join(Self::STATE_DIR))
    }

    /// Where its devices, rooms, name and setup are saved: `config.json`,
    /// created by the first save when it is not there yet.
    pub fn config_store(&self) -> anyhow::Result<JsonConfigStore> {
        let store = JsonConfigStore::new(self.dir.join(Self::CONFIG_FILE));
        if self.config_found {
            Ok(store)
        } else {
            store.or_new(&self.config)
        }
    }

    /// Where its screen is saved: `dashboard.json`.
    pub fn dashboard_store(&self) -> JsonFileStore {
        JsonFileStore::new(self.dir.join(Self::DASHBOARD_FILE))
    }

    /// Where its scenes are kept: `scenes.json`, next to the dashboard.
    pub fn scenes_path(&self) -> PathBuf {
        self.dir.join(Self::SCENES_FILE)
    }

    /// Where its settings PIN is kept: `settings-pin.json`.
    pub fn pin_store(&self) -> JsonPinFile {
        JsonPinFile::new(self.dir.join(Self::SETTINGS_PIN_FILE))
    }

    /// Starts the Hub for this home with everything saved in the folder
    /// (`options.driver_state` is replaced by [`Self::driver_state`]). Creates
    /// the folder if it is not there (empty: the files come with the first
    /// saves).
    /// The rest (apps to connect, the UI, the link to phones) is up to the
    /// caller, as with [`Hub::start`].
    pub async fn start(self, registry: &Registry, options: HubOptions) -> anyhow::Result<Hub> {
        let options = HubOptions {
            driver_state: self.driver_state(),
            away_file: Some(self.away_path()),
            notices_file: Some(self.dir.join(crate::notices::NOTICES_FILE)),
            ..options
        };
        // The stores write next to their files: the folder must exist.
        std::fs::create_dir_all(&self.dir)
            .with_context(|| format!("could not create {}", self.dir.display()))?;
        let config_store = self.config_store()?;
        let dashboard_store = self.dashboard_store();
        let pin_store = self.pin_store();
        let scenes = self.scenes_path();
        if self.is_new() {
            tracing::info!(
                dir = %self.dir.display(),
                "no home set up here yet: the panel walks you through it"
            );
        } else if !self.config.setup.is_done() {
            tracing::info!(dir = %self.dir.display(), "the home is not set up yet: the panel walks you through it");
        } else {
            tracing::info!(dir = %self.dir.display(), "loading the home");
        }
        let hub = Hub::start(&self.config, self.dashboard, registry, options).await?;
        Ok(hub
            .with_dashboard_store(dashboard_store)
            .with_scenes_file(scenes)
            .with_config_store(config_store)
            .with_pin_store(pin_store))
    }

    /// Where the household's choice about away from home is kept: read
    /// before the link starts ([`crate::read_away_choice`]), so it starts as
    /// chosen.
    pub fn away_path(&self) -> PathBuf {
        self.dir.join(Self::AWAY_FILE)
    }
}

/// Creates `dir` (and its parents) if missing and makes it readable by its
/// owner only (mode 0700 on unix), also when it was there already.
fn create_private_dir(dir: &Path) -> anyhow::Result<()> {
    std::fs::create_dir_all(dir).with_context(|| format!("could not create {}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .with_context(|| format!("could not protect {}", dir.display()))?;
    }
    Ok(())
}

/// The file's text; `None` when there is no such file.
fn read_if_there(path: &Path) -> anyhow::Result<Option<String>> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("could not read {}", path.display())),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("vesta-folder-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    /// Before the link starts in a folder: there, for its owner only, and
    /// never one used with sign-in off.
    #[test]
    fn a_folder_for_the_link_is_private_and_never_a_development_one() {
        let root = temp_dir("prepare");
        let dir = root.join("nested");
        HomeFolder::prepare(&dir).unwrap();
        assert!(dir.is_dir(), "created");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
            HomeFolder::prepare(&dir).unwrap();
            let mode = std::fs::metadata(&dir).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700, "made private again");
        }
        std::fs::write(dir.join(HomeFolder::DEVELOPMENT_ONLY_FILE), "").unwrap();
        let refused = format!("{:#}", HomeFolder::prepare(&dir).unwrap_err());
        assert!(refused.contains("sign-in is off"), "{refused}");
        assert!(refused.contains("another folder"), "{refused}");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn phones_hear_the_name_the_home_has_or_home() {
        let dir = temp_dir("name");
        assert_eq!(HomeFolder::load(&dir).unwrap().name_for_phones(), "Home");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(HomeFolder::CONFIG_FILE),
            r#"{ "schema_version": 1, "home_name": "", "setup": "pending" }"#,
        )
        .unwrap();
        assert_eq!(HomeFolder::load(&dir).unwrap().name_for_phones(), "Home");
        std::fs::write(
            dir.join(HomeFolder::CONFIG_FILE),
            r#"{ "schema_version": 1, "home_name": "Casa", "setup": "pending" }"#,
        )
        .unwrap();
        assert_eq!(HomeFolder::load(&dir).unwrap().name_for_phones(), "Casa");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
