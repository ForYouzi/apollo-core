/// What a client must know of the machine a core runs on, to use it from elsewhere.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub struct Facts {
    /// `linux`, `macos` or `windows`.
    pub os: String,
    /// `x86_64` or `aarch64`.
    pub arch: String,
    /// The account core runs as.
    pub user: Option<String>,
    /// Its home folder.
    pub home: Option<String>,
    /// The program of a terminal started without one: `shell` in core's config, else this machine's.
    pub shell: Option<String>,
    /// Where programs keep their settings: XDG_CONFIG_HOME, else `~/.config`, on Windows `%APPDATA%`.
    pub config_home: String,
}

pub fn facts(config: &std::path::Path) -> Facts {
    Facts {
        os: std::env::consts::OS.into(),
        arch: std::env::consts::ARCH.into(),
        user: super::user(),
        home: super::home().ok(),
        shell: crate::config::load(config).unwrap_or_default().shell().ok().and_then(|argv| argv.into_iter().next()),
        config_home: crate::paths::config_home().display().to_string(),
    }
}
