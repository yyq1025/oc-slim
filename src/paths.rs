//! Where the server keeps its files. The `XDG_*` variables are honoured on every system.

use std::env;
use std::path::PathBuf;

use anyhow::Result;
use etcetera::base_strategy::{BaseStrategy, Xdg};

pub const APP: &str = "oc-slim";

#[derive(Debug, Clone)]
pub struct Paths {
    pub home: PathBuf,
    pub config: PathBuf,
    pub data: PathBuf,
    pub database: PathBuf,
    pub tmp: PathBuf,
}

impl Paths {
    pub fn from_env() -> Result<Self> {
        let xdg = Xdg::new()?;
        let data = xdg.data_dir().join(APP);
        let config = setting("CONFIG_DIR").map_or_else(|| xdg.config_dir().join(APP), PathBuf::from);
        // A relative path in OC_SLIM_DB is meant inside the data folder.
        let database = data.join(setting("DB").unwrap_or_else(|| format!("{APP}.db")));
        Ok(Self { home: xdg.home_dir().to_owned(), config, data, database, tmp: env::temp_dir().join(APP) })
    }
}

/// The value of `OC_SLIM_<name>`, unless it is empty.
pub fn setting(name: &str) -> Option<String> {
    env::var(format!("OC_SLIM_{name}")).ok().filter(|value| !value.is_empty())
}
