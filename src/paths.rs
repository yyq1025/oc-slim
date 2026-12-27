//! Where the server keeps its files. The `XDG_*` variables are honoured on every system.

use std::env;
use std::path::PathBuf;

use anyhow::Result;
use etcetera::base_strategy::{BaseStrategy, Xdg};

use crate::switches::Switches;

/// The version of opencode whose files, database and interface this program knows.
pub const OPENCODE: &str = "2.6.7";

pub const APP: &str = "oc-slim";

/// Whose settings and conversations the server works with.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Identity {
    Own,
    /// Those of the installed opencode, in whose place the server steps.
    Opencode,
}

impl Identity {
    fn app(self) -> &'static str {
        match self {
            Self::Own => APP,
            Self::Opencode => "opencode",
        }
    }

    /// The version that clients are told.
    pub fn version(self) -> &'static str {
        match self {
            Self::Own => env!("CARGO_PKG_VERSION"),
            Self::Opencode => OPENCODE,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Paths {
    pub home: PathBuf,
    pub config: PathBuf,
    pub data: PathBuf,
    /// For files that only this program understands, never shared with opencode.
    pub own: PathBuf,
    pub database: PathBuf,
    /// Tells the clients of opencode where the server is.
    pub registration: PathBuf,
    /// Tells this program where its server is.
    pub entry: PathBuf,
    pub tmp: PathBuf,
    pub switches: Switches,
}

impl Paths {
    pub fn from_env(identity: Identity) -> Result<Self> {
        let (app, xdg) = (identity.app(), Xdg::new()?);
        let setting = |name: &str| match identity {
            Identity::Own => setting(name),
            Identity::Opencode => variable(&format!("OPENCODE_{name}")),
        };
        let data = xdg.data_dir().join(app);
        let state = xdg.state_dir().unwrap_or_else(|| xdg.home_dir().join(".local/state"));
        Ok(Self {
            home: xdg.home_dir().to_owned(),
            config: setting("CONFIG_DIR").map_or_else(|| xdg.config_dir().join(app), PathBuf::from),
            // A relative path is meant inside the data folder.
            database: data.join(setting("DB").unwrap_or_else(|| format!("{app}.db"))),
            data,
            own: xdg.data_dir().join(APP),
            registration: state.join("opencode").join("service.json"),
            entry: state.join(APP).join("service.json"),
            tmp: env::temp_dir().join(app),
            switches: Switches::read(setting),
        })
    }
}

/// The value of `OC_SLIM_<name>`, unless it is empty.
pub fn setting(name: &str) -> Option<String> {
    variable(&format!("OC_SLIM_{name}"))
}

fn variable(name: &str) -> Option<String> {
    env::var(name).ok().filter(|value| !value.is_empty())
}
